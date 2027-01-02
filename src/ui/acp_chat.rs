use super::*;
use crate::{
    acp,
    attachment::{Attachments, ImageAttachment},
    question::{Answer, Question},
    session_config::{Config, DefaultConfigStep, SelectConfig, default_steps_for_member},
    store::{
        Bot, Conversation, GroupMember, Library, MessageQueues, PermissionMode, QueuedMessage,
        ReplyTiming, ReplyTimings, SavedConfigOption, SavedSessionConfig,
    },
};
use agent_client_protocol::v1::schema::{
    AvailableCommand, ContentBlock, PermissionOptionId, PermissionOptionKind, SessionConfigId,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
    SessionConfigValueId, SessionId, SessionUpdate, ToolCallContent, ToolCallId, ToolCallLocation,
    ToolCallStatus,
};
use gpui::{
    base::motion::{Transition, transition},
    component::{
        menu::{DropdownMenu, PopupMenuItem},
        popover::{Popover, PopoverState},
        scroll::ScrollableElement,
        skeleton::Skeleton,
        spinner::Spinner,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

mod attachments;
mod background;
mod background_tasks;
mod cache;
pub(in crate::ui) mod cli;
mod collaboration;
mod collaboration_card;
pub(in crate::ui) mod composer;
mod connected;
mod details;
pub(super) mod groups;
mod links;
mod plan;
pub(super) mod questions;
mod queue;
mod references;
mod replay;
mod replies;
pub(in crate::ui) mod scratch_notes;
mod token_speed;
mod transcript;
use attachments::{AttachmentSource, DraftAttachment};
pub(super) use attachments::{
    ImagePreview, ImagePreviewItem, ImageSaveSource, append_save_menu_items, prompt_save_image,
};
use composer::{LocalCommand, PopupAction, PopupItem, PopupState, WorkspaceEntry};
use scratch_notes::{ScratchAction, ScratchNotesData, ScratchNotesState};
pub(super) use transcript::Transcript;
use transcript::{Entry, MessageDetails, ReplyKeys, RoleInChat, SteerStatus, Tool};
pub(super) use yi_session::SessionStatus;
use yi_session::{
    Permission, Phase, ReplyOutcome, Session,
    worker::{
        Delivery, Posted, Record,
        turn::{Effect, SteerOutcome},
    },
};

const APPROVAL_MAX_HEIGHT: f32 = 210.;
const REGENERATE_PROMPT_PREFIX: &str =
    "请针对我上一条请求重新生成一次回复（尝试更清晰或不同的实现方案）：\n\n";
const REGENERATE_PROMPT_PREFIX_EN: &str =
    "Please regenerate a reply for my previous request (try a clearer or different approach):\n\n";
const REGENERATE_DISPLAY_PREFIX: &str = "↻ 重新生成\n\n";
const REGENERATE_DISPLAY_PREFIX_EN: &str = "↻ Regenerate\n\n";

fn regenerate_prompt_prefix() -> &'static str {
    t(REGENERATE_PROMPT_PREFIX_EN, REGENERATE_PROMPT_PREFIX)
}

fn regenerate_display_prefix() -> &'static str {
    t(REGENERATE_DISPLAY_PREFIX_EN, REGENERATE_DISPLAY_PREFIX)
}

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
    Question(String, Uuid, Uuid, questions::QuestionAction),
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
    ToggleBackgroundTasks(String),
    DismissBackgroundTasks(String),
    PrefillStopBackgroundTask(String, ChatSurface, String),
    Scratch(ScratchAction),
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
    MoveToScratchpad,
    Remove,
}

pub(super) fn task(view: &View) -> Option<&Conversation> {
    view.library.session()
}

pub(super) trait StatusLabel {
    fn label(self) -> &'static str;
}

impl StatusLabel for SessionStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Approval => t("Needs approval", "待审批"),
            Self::Question => t("Needs answer", "待回答"),
            Self::Failed => t("Error", "有错误"),
            Self::Running => t("Running", "运行中"),
            Self::Connecting => t("Connecting", "连接中"),
            Self::Queued => t("Queued", "有排队消息"),
            Self::Unread => t("Done · Unread", "已完成 · 未读"),
            Self::Ready => t("Idle", "空闲"),
            Self::Offline => t("Offline", "未连接"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PendingTarget {
    Session(String),
    Group(Uuid),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PendingSeverity {
    NeedsAttention = 0,
    Unread = 1,
    Running = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingItem {
    pub(super) target: PendingTarget,
    pub(super) status: SessionStatus,
    pub(super) severity: PendingSeverity,
    pub(super) label: String,
    pub(super) context_name: String,
    pub(super) same_workspace: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingQueueSummary {
    pub(super) total: usize,
    pub(super) attention_count: usize,
    pub(super) unread_count: usize,
    pub(super) running_count: usize,
    pub(super) next: PendingItem,
}

pub(super) fn select_pending_queue<T: Ord + Copy>(
    library: &Library,
    active_target: Option<&PendingTarget>,
    secondary_active_target: Option<&PendingTarget>,
    unread_group_mentions: &BTreeSet<Uuid>,
    session_info: impl Fn(&Conversation) -> Option<(SessionStatus, Option<T>)>,
) -> Option<PendingQueueSummary> {
    type PendingSortKey<T> = (PendingSeverity, SessionStatus, Option<T>, u8, String);

    let current_workspace_id = library.workspace().map(|w| w.id.as_str());
    let selected_group = library.selected_group();
    let mut entries: Vec<(PendingSortKey<T>, PendingItem)> = Vec::new();

    for (project, workspace) in library.workspaces() {
        let same_workspace = current_workspace_id == Some(workspace.id.as_str());
        let workspace_label = if project.scratch {
            t("Chat", "对话").to_owned()
        } else {
            workspace.name.clone()
        };
        for session in &workspace.sessions {
            if session.archived || session.is_group_member() {
                continue;
            }
            if session.is_regular() {
                if !project.scratch && session.closed {
                    continue;
                }
            } else if session.closed {
                continue;
            }
            let Some((status, timestamp)) = session_info(session) else {
                continue;
            };
            let severity = match status {
                SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
                    PendingSeverity::NeedsAttention
                }
                SessionStatus::Unread => PendingSeverity::Unread,
                SessionStatus::Running => PendingSeverity::Running,
                _ => continue,
            };
            let context_name = if session.is_scheduled() {
                t("Scheduled", "定时任务").to_owned()
            } else if session.side_chat {
                tf!("{workspace_label} · Side", "{workspace_label} · 边栏")
            } else {
                workspace_label.clone()
            };
            let item = PendingItem {
                target: PendingTarget::Session(session.slug.clone()),
                status,
                severity,
                label: session.name.clone(),
                context_name,
                same_workspace: same_workspace && session.is_regular(),
            };
            entries.push(((severity, status, timestamp, 0, session.slug.clone()), item));
        }
    }

    for (_, workspace, group) in library.ordered_groups() {
        let is_selected_group = selected_group == Some(group.id);
        let mut best: Option<(PendingSeverity, SessionStatus)> = None;
        let mut earliest_attention: Option<T> = None;
        let mut earliest_unread: Option<T> = None;
        let mut earliest_running: Option<T> = None;
        for member in &group.members {
            let Some(session) = workspace
                .sessions
                .iter()
                .find(|s| s.slug == member.slug && !s.archived)
            else {
                continue;
            };
            let Some((status, timestamp)) = session_info(session) else {
                continue;
            };
            match status {
                SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
                    let cand = (PendingSeverity::NeedsAttention, status);
                    best = Some(best.map_or(cand, |prev| prev.min(cand)));
                    if let Some(ts) = timestamp
                        && earliest_attention.is_none_or(|cur| ts < cur)
                    {
                        earliest_attention = Some(ts);
                    }
                }
                SessionStatus::Unread if !is_selected_group => {
                    let cand = (PendingSeverity::Unread, status);
                    best = Some(best.map_or(cand, |prev| prev.min(cand)));
                    if let Some(ts) = timestamp
                        && earliest_unread.is_none_or(|cur| ts < cur)
                    {
                        earliest_unread = Some(ts);
                    }
                }
                SessionStatus::Running => {
                    let cand = (PendingSeverity::Running, status);
                    best = Some(best.map_or(cand, |prev| prev.min(cand)));
                    if let Some(ts) = timestamp
                        && earliest_running.is_none_or(|cur| ts < cur)
                    {
                        earliest_running = Some(ts);
                    }
                }
                _ => {}
            }
        }
        if !is_selected_group && unread_group_mentions.contains(&group.id) {
            let cand = (PendingSeverity::Unread, SessionStatus::Unread);
            best = Some(best.map_or(cand, |prev| prev.min(cand)));
        }
        let Some((severity, status)) = best else {
            continue;
        };
        let timestamp = match severity {
            PendingSeverity::NeedsAttention => earliest_attention,
            PendingSeverity::Unread => earliest_unread,
            PendingSeverity::Running => earliest_running,
        };
        let item = PendingItem {
            target: PendingTarget::Group(group.id),
            status,
            severity,
            label: group.name.clone(),
            context_name: t("Group", "群聊").to_owned(),
            same_workspace: false,
        };
        entries.push(((severity, status, timestamp, 1, group.id.to_string()), item));
    }

    if entries.is_empty() {
        return None;
    }

    entries.sort_by(|(a, _), (b, _)| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| match (&a.2, &b.2) {
                (Some(lhs), Some(rhs)) => lhs.cmp(rhs),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.cmp(&b.4))
    });

    let total = entries.len();
    let attention_count = entries
        .iter()
        .filter(|(_, item)| item.severity == PendingSeverity::NeedsAttention)
        .count();
    let unread_count = entries
        .iter()
        .filter(|(_, item)| item.severity == PendingSeverity::Unread)
        .count();
    let running_count = entries
        .iter()
        .filter(|(_, item)| item.severity == PendingSeverity::Running)
        .count();

    let pick_next_in_tier = |tier: &[(PendingSortKey<T>, PendingItem)]| -> Option<PendingItem> {
        let is_viewed = |target: &PendingTarget| {
            active_target == Some(target) || secondary_active_target == Some(target)
        };
        if !tier.iter().any(|(_, item)| !is_viewed(&item.target)) {
            return None;
        }
        let current_idx = active_target
            .and_then(|active| tier.iter().position(|(_, item)| &item.target == active))
            .or_else(|| {
                secondary_active_target
                    .and_then(|active| tier.iter().position(|(_, item)| &item.target == active))
            });
        if let Some(idx) = current_idx {
            for offset in 1..tier.len() {
                let cand = &tier[(idx + offset) % tier.len()].1;
                if !is_viewed(&cand.target) {
                    return Some(cand.clone());
                }
            }
            None
        } else {
            let top_severity = tier[0].1.severity;
            Some(
                tier.iter()
                    .find(|(_, item)| item.severity == top_severity && item.same_workspace)
                    .unwrap_or(&tier[0])
                    .1
                    .clone(),
            )
        }
    };

    let running_split =
        entries.partition_point(|(_, item)| item.severity != PendingSeverity::Running);
    let (actionable, running) = entries.split_at(running_split);
    let next = pick_next_in_tier(actionable).or_else(|| pick_next_in_tier(running))?;

    Some(PendingQueueSummary {
        total,
        attention_count,
        unread_count,
        running_count,
        next,
    })
}

fn composer_placeholder(send_key: SendKey) -> String {
    match send_key {
        SendKey::Enter => t(
            "Continue chatting, @ to reference sessions, models, or files, / for commands",
            "继续对话，@ 引用会话、模型或文件，/ 使用命令",
        )
        .into(),
        SendKey::ControlEnter => t(
            "Continue chatting, @ to reference sessions, models, or files, / for commands (Ctrl+Enter to send)",
            "继续对话，@ 引用会话、模型或文件，/ 使用命令（Ctrl+Enter 发送）",
        )
        .into(),
    }
}

fn side_composer_placeholder(send_key: SendKey) -> String {
    match send_key {
        SendKey::Enter => t(
            "Message collaboration session, @ to reference, / for commands",
            "给协作会话发消息，@ 引用，/ 命令",
        )
        .into(),
        SendKey::ControlEnter => t(
            "Message collaboration session (Ctrl+Enter to send)",
            "给协作会话发消息（Ctrl+Enter 发送）",
        )
        .into(),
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScheduledSessionConfig {
    pub(super) model: Option<String>,
    pub(super) effort: settings::DefaultThoughtLevel,
    pub(super) fast: Option<bool>,
    pub(super) full_access: bool,
}

fn configured_default_model_for<'a>(
    library: &'a Library,
    defaults: &'a settings::ChatDefaults,
    task: &Conversation,
) -> Option<&'a str> {
    library
        .group_member(&task.slug)
        .and_then(|m| m.model.as_deref())
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or_else(|| {
            task.bot_id
                .and_then(|id| library.global_bot(id))
                .filter(|bot| bot.agent == task.agent)
                .and_then(|b| b.defaults.model.as_deref())
                .or_else(|| defaults.default_model(task.agent))
                .map(str::trim)
                .filter(|model| !model.is_empty())
        })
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
            chat.core.phase,
            Phase::Offline | Phase::Connecting | Phase::LoadingConfig
        )
    {
        return None;
    }
    let configured = chat
        .fallback_model
        .as_ref()
        .map(|v| v.value.0.as_ref())
        .or_else(|| {
            task.session_config
                .model
                .as_ref()
                .map(|m| m.value.0.as_ref())
        })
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
    let id = chat
        .fallback_model
        .as_ref()
        .map(|m| m.id.clone())
        .or_else(|| task.session_config.model.as_ref().map(|m| m.id.clone()))
        .filter(|id| !id.0.trim().is_empty())
        .unwrap_or_else(|| cached_model_config_id(provider_configs, task.agent));
    Some(Arc::new(SelectConfig {
        id,
        category: SessionConfigOptionCategory::Model,
        current,
        choices,
    }))
}

pub(super) fn model_matches_query(name: &str, value: &str, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let name_lower = name.to_lowercase();
    let value_lower = value.to_lowercase();
    trimmed
        .split_whitespace()
        .map(str::to_lowercase)
        .all(|term| name_lower.contains(&term) || value_lower.contains(&term))
}

fn build_model_choice_tooltip(
    name: &str,
    value: &str,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let full_name = name.to_owned();
    let model_id =
        (!value.is_empty() && !value.eq_ignore_ascii_case(name)).then(|| value.to_owned());
    Tooltip::element(move |_, cx| {
        let full_name = full_name.clone();
        let model_id = model_id.clone();
        col()
            .debug_selector(|| "model-choice-tooltip".into())
            .gap_0p5()
            .child(div().text_sm().child(full_name))
            .when_some(model_id, |c, id| {
                c.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(id),
                )
            })
    })
    .build(window, cx)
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
        tf!("Switching to {}…", "切换至 {}…", display_agent.name())
    } else if matches!(phase, Phase::Connecting) && showing_cache {
        t("Restoring session…", "正在恢复会话…").to_owned()
    } else if matches!(phase, Phase::Connecting) {
        tf!("Connecting to {}…", "连接 {}…", display_agent.name())
    } else if matches!(phase, Phase::LoadingConfig) {
        tf!("Loading {} models…", "加载 {} 模型…", display_agent.name())
    } else if switching_model {
        current_model_name
            .map(str::to_owned)
            .unwrap_or_else(|| t("Switching model…", "切换模型中…").to_owned())
    } else if let Some(name) = current_model_name {
        name.to_owned()
    } else if can_switch_provider {
        display_agent.name().to_owned()
    } else if matches!(phase, Phase::Offline) {
        t("Connect to select model", "连接后选择模型").to_owned()
    } else {
        t("Runtime default model", "运行时默认模型").to_owned()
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
    session: Option<acp::SavedSession>,
    restore: Option<acp::Restore>,
    config_revision: u64,
    models: Option<Arc<SelectConfig>>,
    fallback_model: Option<SavedConfigOption>,
    previous_fallback_model: Option<Option<SavedConfigOption>>,
    thoughts: Option<Arc<SelectConfig>>,
    speeds: Option<Arc<SelectConfig>>,
    modes: Option<Arc<SelectConfig>>,
    requested_mode: Option<PermissionMode>,
    pending_defaults: VecDeque<DefaultConfigStep>,
    applying_default: bool,
    defaults_enqueued: bool,
    core: Session,
    entries: Vec<Entry>,
    steer_entries: HashMap<usize, usize>,
    activity_expanded: HashMap<usize, bool>,
    turn_timings: HashMap<usize, MessageDetails>,
    active_turn: Option<ActiveTurn>,
    token_speed: token_speed::TokenSpeedTracker,
    flow_reply: Option<tokio::sync::oneshot::Sender<Result<String, String>>>,
    group_turn: Option<Uuid>,
    group_result: Option<groups::GroupResult>,
    notification_turn: Option<Uuid>,
    helper_finished: bool,
    helper_retry_after: Option<Instant>,
    tools: HashMap<ToolCallId, Tool>,
    subagent_states: HashMap<ToolCallId, transcript::subagents::AntigravitySubagentState>,
    subagent_poll: Option<Task<()>>,
    subagent_poll_generation: Uuid,
    subagent_poll_key: (usize, usize, usize, bool),
    background_tasks: background_tasks::BackgroundTasksState,
    runtime_steering_supported: Option<bool>,
    question_cards: HashMap<Uuid, questions::QuestionCard>,
    connected_queue: VecDeque<QueuedMessage>,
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
    workbench_skills: Vec<AvailableCommand>,
    usage: acp::ContextUsage,
    injected_prompt: Option<String>,
    connected_at: Option<chrono::DateTime<chrono::Local>>,
    background_idle_since: Option<Instant>,
    transcript: Transcript,
    reading: ReadingState,
    unread_completed_at: Option<chrono::DateTime<chrono::Local>>,
    last_activity_at: Option<chrono::DateTime<chrono::Local>>,
    error: Option<String>,
    error_unread: bool,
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
    pub(super) fn has_unread_error(&self) -> bool {
        self.error_unread && (self.error.is_some() || self.queue_error.is_some())
    }

    pub(super) fn set_error(&mut self, error: String) {
        self.error = Some(error);
        self.error_unread = true;
    }

    pub(super) fn clear_error(&mut self) {
        self.error = None;
        if self.queue_error.is_none() {
            self.error_unread = false;
        }
    }

    fn set_queue_error(&mut self, error: Option<String>) {
        self.queue_error = error;
        if self.queue_error.is_some() {
            self.error_unread = true;
        } else if self.error.is_none() {
            self.error_unread = false;
        }
    }

    pub(super) fn mark_error_read(&mut self) -> bool {
        std::mem::replace(&mut self.error_unread, false)
    }

    pub(super) fn mark_read(&mut self) -> bool {
        let unread_completed = self.unread_completed_at.take().is_some();
        let unread_error = self.mark_error_read();
        unread_completed || unread_error
    }

    pub(super) fn has_agent_reply_after(&self, entry: usize) -> bool {
        self.entries
            .get(entry.saturating_add(1)..)
            .is_some_and(|tail| {
                tail.iter().any(|item| {
                    matches!(
                        item,
                        Entry::Message(RoleInChat::Agent, _, text, _) if !text.trim().is_empty()
                    )
                })
            })
    }

    pub(super) fn confirm_steer_early(&mut self, entry: usize) -> Option<Option<Uuid>> {
        let Some(Entry::Message(RoleInChat::User, _, _, Some(timing))) =
            self.entries.get_mut(entry)
        else {
            return None;
        };
        if timing.steer != Some(SteerStatus::Pending) {
            return None;
        }
        timing.steer = Some(SteerStatus::Confirmed);
        let notification = timing.notification;
        let wire_entry = self
            .steer_entries
            .iter()
            .find_map(|(&wire, &actual)| (actual == entry).then_some(wire))
            .unwrap_or(entry);
        let _ = self.core.replies.confirm_steer(wire_entry, None);
        Some(notification)
    }

    fn resolve_steer_entry(&self, wire_entry: usize) -> usize {
        self.steer_entries
            .get(&wire_entry)
            .copied()
            .unwrap_or(wire_entry)
    }

    fn is_steer_confirmed(&self, wire_entry: usize, outcome: &SteerOutcome) -> bool {
        let actual = self.resolve_steer_entry(wire_entry);
        let already_confirmed = matches!(
            self.entries.get(actual),
            Some(Entry::Message(RoleInChat::User, _, _, Some(timing)))
                if timing.steer == Some(SteerStatus::Confirmed)
        );
        already_confirmed
            || matches!(outcome, SteerOutcome::Accepted)
            || (matches!(outcome, SteerOutcome::Cancelled) && self.has_agent_reply_after(actual))
    }

    fn revert_rejected_notification(&mut self, wire_entry: usize, id: Uuid) {
        let actual = self.resolve_steer_entry(wire_entry);
        if let Some(Entry::Message(RoleInChat::User, _, text, Some(timing))) =
            self.entries.get_mut(actual)
            && timing.notification == Some(id)
        {
            text.clear();
            timing.notification = None;
            timing.steer = None;
            timing.suppressed = true;
            self.transcript.revert_notification_entry(actual, id);
        }
    }

    fn apply_steer_result(&mut self, entry: usize, outcome: SteerOutcome) -> Option<String> {
        let actual = self.resolve_steer_entry(entry);
        let confirmed = matches!(outcome, SteerOutcome::Accepted)
            || (matches!(outcome, SteerOutcome::Cancelled) && self.has_agent_reply_after(actual));
        if let Some(Entry::Message(RoleInChat::User, _, _, Some(timing))) =
            self.entries.get_mut(actual)
        {
            if timing.steer == Some(SteerStatus::Confirmed) {
                return None;
            }
            timing.steer = Some(if confirmed {
                SteerStatus::Confirmed
            } else {
                SteerStatus::Unconfirmed
            });
        }
        match outcome {
            SteerOutcome::Rejected(error) => {
                Some(tf!("Steer unconfirmed · {error}", "插话未确认 · {error}"))
            }
            _ => None,
        }
    }

    fn restore_mode(&mut self, saved: Option<&PermissionMode>) {
        let Some(saved) = saved else { return };
        let Some(modes) = self.modes.as_ref().filter(|modes| {
            modes.id == saved.id
                && modes
                    .choices
                    .iter()
                    .any(|choice| choice.value == saved.value)
        }) else {
            self.set_error(
                t(
                    "The previously selected permission mode is unavailable in the current runtime. Please choose again.",
                    "上次选择的权限模式在当前运行时不可用，请重新选择。",
                )
                .into(),
            );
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
            self.core.phase = Phase::RestoringMode;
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

    #[cfg(test)]
    fn enqueue_defaults(
        &mut self,
        agent: Agent,
        defaults: &settings::ChatDefaults,
        bot: Option<&Bot>,
        has_saved_mode: bool,
    ) {
        self.enqueue_defaults_for_member(agent, defaults, bot, None, has_saved_mode);
    }

    fn enqueue_defaults_for_member(
        &mut self,
        agent: Agent,
        defaults: &settings::ChatDefaults,
        bot: Option<&Bot>,
        member: Option<&GroupMember>,
        has_saved_mode: bool,
    ) {
        if self.defaults_enqueued {
            return;
        }
        self.defaults_enqueued = true;
        self.pending_defaults.extend(default_steps_for_member(
            agent,
            defaults,
            bot,
            member,
            has_saved_mode,
        ));
    }

    fn enqueue_saved_config(&mut self, saved: &SavedSessionConfig, ensure_full_access: bool) {
        if self.defaults_enqueued {
            return;
        }
        self.defaults_enqueued = true;
        self.pending_defaults.extend(saved.restore_steps());
        if ensure_full_access {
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
        if self.core.phase != Phase::Idle {
            return false;
        }
        let supported = self.supports_fallback_model();
        let Some(change) = self.config().next_default(
            &mut self.pending_defaults,
            self.cli_job.as_ref().map(|job| &job.pending),
            supported,
        ) else {
            return false;
        };
        if !self.start_change(change) {
            return false;
        }
        self.applying_default = true;
        true
    }

    fn start_change(&mut self, change: crate::session_config::Change) -> bool {
        let mode = change.mode();
        let fallback = (self.models.is_none()
            && change.category == SessionConfigOptionCategory::Model)
            .then(|| SavedConfigOption {
                id: change.id.clone(),
                value: change.value.clone(),
            });
        if !self.send(change.input()) {
            return false;
        }
        if let Some(next_fb) = fallback {
            self.previous_fallback_model = Some(self.fallback_model.replace(next_fb));
        }
        self.core.phase = if mode.is_some() {
            Phase::SwitchingMode
        } else {
            Phase::SwitchingModel
        };
        self.requested_mode = mode;
        true
    }

    fn follow_reply(&mut self) {
        self.reading = ReadingState::Following;
        self.transcript.list.set_follow_mode(FollowMode::Tail);
    }

    pub(super) fn supports_steer(&self, agent: Agent) -> bool {
        self.runtime_steering_supported
            .unwrap_or_else(|| agent.supports_builtin_steer())
    }

    pub(super) fn can_steer(&self, agent: Agent) -> bool {
        self.core.can_steer() && self.supports_steer(agent) && self.group_turn.is_none()
    }

    fn add_user_message(
        &mut self,
        text: String,
        images: Vec<Arc<RenderImage>>,
        image_attachments: Vec<ImageAttachment>,
        steer: Option<SteerStatus>,
    ) {
        let notification = self.notification_turn.filter(|_| steer.is_none());
        self.add_user_message_with_notification(
            text,
            images,
            image_attachments,
            steer,
            notification,
        );
    }

    fn add_user_message_with_notification(
        &mut self,
        text: String,
        images: Vec<Arc<RenderImage>>,
        image_attachments: Vec<ImageAttachment>,
        steer: Option<SteerStatus>,
        notification: Option<Uuid>,
    ) {
        let now = chrono::Local::now();
        self.last_activity_at = Some(now);
        self.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            text,
            Some(MessageDetails {
                notification,
                ended_at: Some(now),
                elapsed: None,
                avg_tokens_per_sec: None,
                steer,
                suppressed: false,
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
        let saved_images = attachments.images.clone();
        let posted = Posted::new(display.clone(), message, group, None);
        if !self.send_recorded(acp::Input::Prompt(wire_text, attachments), Some(posted)) {
            return false;
        }
        self.group_turn = group;
        self.notification_turn = message.and_then(|(id, notify)| notify.then_some(id));
        self.helper_finished = false;
        self.helper_retry_after = None;
        self.clear_error();
        self.add_user_message(display, previews, saved_images, None);
        self.interrupt_tools(t("Interrupted", "已中断"));
        self.active_turn = Some(ActiveTurn {
            first_entry: self.entries.len(),
            started_at: Instant::now(),
            finished: None,
        });
        self.token_speed.begin_turn(Instant::now());
        true
    }

    fn queue_result<T>(&mut self, result: anyhow::Result<T>) -> Option<T> {
        match result {
            Ok(value) => {
                self.set_queue_error(None);
                Some(value)
            }
            Err(error) => {
                self.set_queue_error(Some(format!("{error:#}")));
                None
            }
        }
    }

    fn send_steer(
        &mut self,
        id: Uuid,
        text: String,
        attachments: Attachments,
        previews: Vec<Arc<RenderImage>>,
    ) -> bool {
        self.send_steer_with_options(id, text, attachments, previews, false, false)
    }

    fn send_steer_with_options(
        &mut self,
        id: Uuid,
        text: String,
        attachments: Attachments,
        previews: Vec<Arc<RenderImage>>,
        notification: bool,
        auto: bool,
    ) -> bool {
        let entry = self.entries.len();
        let display = attachments.prompt_text(&text).into_owned();
        let images = attachments.images.clone();
        let posted = Posted::new(display.clone(), Some((id, notification)), None, Some(entry));
        let sent = self.send_recorded(
            acp::Input::Steer {
                entry,
                text,
                attachments,
            },
            Some(posted),
        );
        if sent {
            self.steer_entries.insert(entry, entry);
            self.add_user_message_with_notification(
                display,
                previews,
                images,
                Some(SteerStatus::Pending),
                notification.then_some(id),
            );
            if !auto {
                self.clear_error();
                self.follow_reply();
            }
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
        self.send_queued_internal(queues, slug, index, steer, false)
    }

    fn send_queued_auto_steer(
        &mut self,
        queues: &mut MessageQueues,
        slug: &str,
        index: usize,
    ) -> bool {
        self.send_queued_internal(queues, slug, index, true, true)
    }

    fn send_queued_internal(
        &mut self,
        queues: &mut MessageQueues,
        slug: &str,
        index: usize,
        steer: bool,
        auto: bool,
    ) -> bool {
        let result = queues.send_queued(
            slug,
            index,
            steer,
            self.can_receive_notification(),
            |message| {
                let previews = message
                    .attachments
                    .images
                    .iter()
                    .filter_map(attachments::render_image)
                    .collect();
                if steer {
                    self.send_steer_with_options(
                        message.id,
                        message.text.clone(),
                        message.attachments.clone(),
                        previews,
                        message.notification,
                        auto,
                    )
                } else {
                    self.start_prompt(
                        message.text.clone(),
                        message.attachments.clone(),
                        previews,
                        (message.id, message.notification),
                    )
                }
            },
        );
        self.queue_result(result) == Some(true)
    }

    fn send_on_connect(&mut self, queues: &mut Result<MessageQueues, String>, slug: &str) -> bool {
        if self.core.phase != Phase::Idle
            || self.cli_job.is_some()
            || !std::mem::take(&mut self.send_on_connect)
        {
            return false;
        }
        match queues {
            Ok(queues) => self.send_queued(queues, slug, 0, false),
            Err(error) => {
                self.set_queue_error(Some(error.clone()));
                false
            }
        }
    }

    fn turn_status(&self, turn: &ActiveTurn) -> &'static str {
        if self.core.phase == Phase::Cancelling {
            t("Cancelling…", "正在取消…")
        } else if !self.core.permissions().is_empty() {
            t("Waiting for approval", "等待审批")
        } else if !self.core.questions().is_empty() {
            t("Waiting for answer", "等待回答")
        } else {
            let prompt_text = turn
                .first_entry
                .checked_sub(1)
                .and_then(|idx| self.entries.get(idx))
                .and_then(|entry| match entry {
                    Entry::Message(RoleInChat::User, _, text, _) => Some(text.as_str()),
                    _ => None,
                });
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
                    let compacting = ids.iter().any(|id| {
                        self.tools.get(id).is_some_and(|tool| {
                            tool.interrupted.is_none()
                                && matches!(
                                    tool.status,
                                    ToolCallStatus::Pending | ToolCallStatus::InProgress
                                )
                                && (tool.title.contains(acp::compact_tool_title())
                                    || tool.title.contains(acp::COMPACT_TOOL_TITLE)
                                    || tool.title.contains("压缩上下文")
                                    || tool.title.to_ascii_lowercase().contains("compact context")
                                    || tool
                                        .title
                                        .to_ascii_lowercase()
                                        .contains("compact session context"))
                        })
                    });
                    if compacting {
                        t("Compacting context…", "正在压缩上下文…")
                    } else {
                        t("Running tools…", "正在处理工具调用…")
                    }
                }
                Some(Entry::Message(RoleInChat::Agent, ..)) => {
                    if self.has_running_background_tasks() {
                        t(
                            "Replying · background task running…",
                            "正在回复 · 后台任务运行中…",
                        )
                    } else {
                        t("Replying…", "正在回复…")
                    }
                }
                Some(Entry::Thought { .. }) => {
                    if prompt_text.is_some_and(acp::is_compact_command) {
                        t("Compacting context…", "正在压缩上下文…")
                    } else {
                        t("Thinking", "思考中")
                    }
                }
                _ => {
                    if prompt_text.is_some_and(acp::is_compact_command) {
                        t("Compacting context…", "正在压缩上下文…")
                    } else if prompt_text
                        .is_some_and(|text| acp::parse_slash_command_name(text).is_some())
                    {
                        t("Running command…", "正在执行命令…")
                    } else {
                        t("Thinking", "思考中")
                    }
                }
            }
        }
    }

    fn finish_turn(&mut self, outcome: ReplyOutcome) {
        self.question_cards.clear();
        self.notification_turn = None;
        if let Some(reply) = self.flow_reply.take() {
            let result = match (&outcome, &self.active_turn) {
                (ReplyOutcome::Completed, Some(turn)) => {
                    replies::last_agent_reply(&self.entries[turn.first_entry..])
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            t("The chat returned no flowchart", "会话未返回流程图").to_owned()
                        })
                }
                _ => Err(outcome
                    .status()
                    .1
                    .unwrap_or(t("Flowchart generation cancelled", "流程图生成已取消"))
                    .to_owned()),
            };
            let _ = reply.send(result);
        }
        let Some(turn) = self.active_turn.take() else {
            return;
        };
        let mut timing = turn.finished.unwrap_or_else(|| ReplyTiming {
            completed_at_ms: chrono::Utc::now().timestamp_millis(),
            elapsed: turn.started_at.elapsed(),
            avg_tokens_per_sec: None,
        });
        if timing.avg_tokens_per_sec.is_none() {
            timing.avg_tokens_per_sec = self
                .token_speed
                .average_tokens_per_sec(timing.elapsed, Instant::now());
        }
        self.token_speed.reset();
        self.last_activity_at = chrono::DateTime::from_timestamp_millis(timing.completed_at_ms)
            .map(|time| time.with_timezone(&chrono::Local));
        if let Some(id) = self.group_turn.take() {
            self.group_result = Some(groups::GroupResult::from_outcome(
                id,
                groups::public_text(&self.entries[turn.first_entry..]),
                &outcome,
            ));
        }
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

    fn config(&self) -> Config {
        Config {
            models: self.models.clone(),
            thoughts: self.thoughts.clone(),
            speeds: self.speeds.clone(),
            modes: self.modes.clone(),
        }
    }

    fn apply_config(&mut self, config: Vec<SessionConfigOption>) {
        let slots = Config::new(&config);
        self.config_revision = slots.revision_after(&self.config(), self.config_revision);
        if slots.models.is_some() {
            self.fallback_model = None;
            self.previous_fallback_model = None;
        }
        self.models = slots.models;
        self.thoughts = slots.thoughts;
        self.speeds = slots.speeds;
        self.modes = slots.modes;
    }

    fn release_connection(&mut self) {
        self.background_idle_since = None;
        self.generation = Uuid::new_v4();
        self.attachment_import = None;
        self.core.release();
        self.clear_config();
    }

    fn clear_config(&mut self) {
        self.config_revision = 0;
        self.models = None;
        self.fallback_model = None;
        self.previous_fallback_model = None;
        self.thoughts = None;
        self.speeds = None;
        self.modes = None;
    }

    fn disconnect(&mut self, error: String) {
        let was_opening = self.core.phase.is_opening();
        self.apply_delivery(&acp::Event::Disconnected(error.clone()).into());
        self.disconnected(error, was_opening);
    }

    fn disconnected(&mut self, error: String, was_opening: bool) {
        self.send_on_connect = false;
        self.unread_completed_at = None;
        self.finish_turn(ReplyOutcome::Disconnected(error.clone()));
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
        self.mark_running_background_tasks_cancelled();
        if was_opening && !self.showing_cache {
            self.entries.clear();
            self.steer_entries.clear();
            self.transcript = Transcript::default();
            self.activity_expanded.clear();
            self.tools.clear();
            self.subagent_states.clear();
            self.subagent_poll = None;
            self.subagent_poll_generation = Uuid::nil();
            self.subagent_poll_key = (0, 0, 0, false);
            self.background_tasks.clear();
        }
        self.interrupt_tools(t("Disconnected; check results", "连接已断开，结果待核对"));
        self.clear_config();
        self.requested_mode = None;
        self.runtime_steering_supported = None;
        self.pending_defaults.clear();
        self.applying_default = false;
        self.defaults_enqueued = false;
        if let Some(job) = self.cli_job.take() {
            let _ = job.reply.send(Err(anyhow::anyhow!("{error}")));
        }
        self.set_error(error);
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
                transcript::insert_silent_compact_completions(&mut staging.entries);
                if agent != Agent::CodexChat
                    && agent != Agent::PiChat
                    && transcript::last_turn_is_compact(&staging.entries)
                {
                    staging.usage.mark_compacted_pending_refresh();
                }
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
        self.transcript.invalidate_search(0);
        self.transcript.invalidate_codex_outcomes();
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
            self.steer_entries.clear();
            self.tools.clear();
            self.subagent_states.clear();
            self.subagent_poll = None;
            self.subagent_poll_generation = Uuid::nil();
            self.subagent_poll_key = (0, 0, 0, false);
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
            self.subagent_poll_key = (0, 0, 0, false);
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
        let prev_anchor = (prev_reading != ReadingState::Following)
            .then(|| {
                let scroll = self.transcript.list.logical_scroll_top();
                self.transcript
                    .entry_index_for_row(scroll.item_ix)
                    .and_then(|entry_idx| {
                        let entry = self.entries.get(entry_idx)?;
                        Some((
                            entry_idx,
                            cache::capture_anchor(entry),
                            scroll.offset_in_item,
                        ))
                    })
            })
            .flatten();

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
        self.subagent_poll_key = (0, 0, 0, false);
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

    fn send_recorded(&mut self, input: acp::Input, posted: Option<Posted>) -> bool {
        match self.core.send(input, posted) {
            Ok(accepted) => {
                if accepted {
                    self.background_idle_since = None;
                }
                if self.core.phase == Phase::Cancelling {
                    self.question_cards.clear();
                }
                accepted
            }
            Err(error) => {
                self.disconnect(error.to_string());
                false
            }
        }
    }

    fn status(&self, queued: bool) -> SessionStatus {
        self.core.status(
            queued,
            self.has_unread_error(),
            self.unread_completed_at.is_some(),
        )
    }

    fn current_question_mut(&mut self, token: Uuid) -> Option<&mut questions::QuestionCard> {
        let (first, _) = self.core.questions().front()?;
        if *first != token {
            return None;
        }
        self.question_cards.get_mut(first)
    }

    fn in_compact_turn(&self) -> bool {
        if let Some(turn) = &self.active_turn {
            turn.first_entry
                .checked_sub(1)
                .and_then(|idx| self.entries.get(idx))
                .is_some_and(|entry| {
                    matches!(
                        entry,
                        Entry::Message(RoleInChat::User, _, text, _)
                            if acp::is_compact_command(text)
                    )
                })
        } else {
            transcript::last_turn_is_compact(&self.entries)
        }
    }

    pub(super) fn live_tokens_per_sec(&self, now: Instant) -> f32 {
        if !self.core.phase.is_running() {
            return 0.0;
        }
        self.token_speed.tokens_per_sec(now)
    }

    pub(super) fn floor_tokens_per_sec(&self, now: Instant) -> f32 {
        if !self.core.phase.is_running()
            || !self.core.permissions().is_empty()
            || !self.core.questions().is_empty()
        {
            return 0.0;
        }
        self.token_speed.floor_tokens_per_sec(now)
    }

    pub(super) fn record_stream_chunk(&mut self, update: &SessionUpdate, now: Instant) {
        if self.core.phase.is_opening() || !self.core.phase.is_running() {
            return;
        }
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = &chunk.content {
                    self.token_speed
                        .record_chunk(token_speed::DeltaKind::Visible, &text.text, now);
                }
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                if let ContentBlock::Text(text) = &chunk.content {
                    self.token_speed.record_chunk(
                        token_speed::DeltaKind::Thinking,
                        &text.text,
                        now,
                    );
                }
            }
            _ => {}
        }
    }

    fn has_active_running_tool(&self) -> bool {
        self.tools.values().any(|tool| {
            tool.interrupted.is_none()
                && matches!(
                    tool.status,
                    ToolCallStatus::Pending | ToolCallStatus::InProgress
                )
        })
    }

    pub(super) fn sync_tool_stream_state(&mut self, now: Instant) {
        if self.core.phase.is_opening() || !self.core.phase.is_running() {
            return;
        }
        if self.has_active_running_tool() {
            self.token_speed.pause(now);
        } else if self.core.permissions().is_empty() && self.core.questions().is_empty() {
            self.token_speed.mark_step_waiting(now);
        }
    }

    pub(super) fn settle_stream_usage(&mut self, usage: &acp::ContextUsage, now: Instant) {
        if self.core.phase.is_opening() || !self.core.phase.is_running() {
            return;
        }
        if let Some(last) = &usage.last
            && last.output > 0
        {
            let thinking = (last.reasoning > 0).then_some(last.reasoning);
            let cumulative = usage.total.as_ref().map(|t| t.output).filter(|&o| o > 0);
            self.token_speed
                .settle_request(last.output, thinking, cumulative, now);
        }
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
            let is_compact = self.in_compact_turn();
            self.usage.merge(acp::ContextUsage {
                context_used: (!is_compact).then_some(update.used),
                context_size: Some(update.size),
                total: None,
                last: None,
                cost_amount: update.cost.as_ref().map(|cost| cost.amount),
                cost_currency: update.cost.map(|cost| cost.currency),
                pending_compact_refresh: is_compact && self.active_turn.is_none(),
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
                            self.message(
                                RoleInChat::User,
                                id,
                                t("[Non-text content]", "［非文本内容］").into(),
                            );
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
                let id = chunk.message_id.map(|id| id.0.to_string());
                let mark_unread = match chunk.content {
                    ContentBlock::Image(image) => {
                        if let Some((attachment, render)) =
                            attachments::read_message_image(image.mime_type, image.data)
                        {
                            self.agent_image(id, attachment, render);
                        } else {
                            self.message(
                                RoleInChat::Agent,
                                id,
                                t("[Non-text content]", "［非文本内容］").into(),
                            );
                        }
                        true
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
                            self.agent_image(id, attachment, render);
                            true
                        } else {
                            let text = content(ContentBlock::ResourceLink(link));
                            let has_text = !text.trim().is_empty();
                            self.message(RoleInChat::Agent, id, text);
                            has_text
                        }
                    }
                    other => {
                        let text = content(other);
                        let has_text = !text.trim().is_empty();
                        self.message(RoleInChat::Agent, id, text);
                        has_text
                    }
                };
                if mark_unread
                    && self.reading == ReadingState::History
                    && !self.core.phase.is_opening()
                {
                    self.reading = ReadingState::UnreadReply;
                }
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
        if (running || self.core.phase.is_running())
            && !self.core.phase.is_opening()
            && !self.showing_cache
        {
            self.transcript.mark_fresh(indexed..self.entries.len());
        }
    }

    fn antigravity_invoke_queries(&self) -> Vec<transcript::subagents::InvokeQuery> {
        let mut seen = HashSet::new();
        let mut queries = Vec::new();
        for entry in &self.entries {
            if let Entry::Tools { ids } = entry {
                for id in ids {
                    if let Some(tool) = self.tools.get(id)
                        && tool.is_antigravity_invoke_subagent()
                        && seen.insert(id)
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
    pub(super) connected_states: Option<HashMap<String, yi_engine::cli::desktop::State>>,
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
    pub(super) model_popover_view: std::cell::RefCell<Option<WeakEntity<PopoverState>>>,
    pub(super) model_search_input: Entity<InputState>,
    pub(super) search_input: Entity<InputState>,
    search: transcript::search::ChatSearch,
    search_jump_seq: u64,
    pub(super) scratch_notes: ScratchNotesState,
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
                    .is_some_and(|chat| !matches!(chat.core.phase, Phase::Offline | Phase::Idle))
            })
    }

    pub(super) fn release_provider(&mut self, library: &Library, agent: Agent) {
        for task in library.sessions().filter(|task| task.agent == agent) {
            self.release_idle_connection(task);
        }
        if let Some(data_dir) = self.attachment_dir.parent() {
            acp::mux::shutdown_agent_async(data_dir.to_owned(), agent);
        }
    }

    fn release_idle_connection(&mut self, task: &Conversation) {
        if let Some(chat) = self.tasks.get_mut(&task.slug)
            && chat.core.phase == Phase::Idle
        {
            if let Some(writer) = &self.session_cache {
                writer.save_chat(&task.slug, chat, task.acp.as_ref());
            }
            chat.release_connection();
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
                chat.clear_error();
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
        if let Some(states) = &self.connected_states {
            return states.get(&task.slug)?.provider_session_id.clone();
        }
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
                origin_turn: None,
                steer_attempted: false,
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
                    s.sync_scratch_on_composer_change(ChatSurface::Main, cx);
                    s.persist_active_draft(cx);
                }
                InputEvent::PressEnter {
                    shift,
                    secondary: false,
                } => {
                    if !*shift
                        && s.chats.popup.is_open()
                        && s.chats.popup_surface == ChatSurface::Main
                        && s.confirm_composer_popup(
                            s.settings.general.send_key == SendKey::Enter,
                            w,
                            cx,
                        )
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
                    s.sync_scratch_on_composer_change(ChatSurface::Side, cx);
                    s.persist_side_draft(cx);
                }
                InputEvent::PressEnter {
                    shift,
                    secondary: false,
                } => {
                    if !*shift
                        && s.chats.popup.is_open()
                        && s.chats.popup_surface == ChatSurface::Side
                        && s.confirm_composer_popup(
                            s.settings.general.send_key == SendKey::Enter,
                            w,
                            cx,
                        )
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
        let image_notifier = crate::ui::markdown_image::notifier(cx);
        cx.observe(&image_notifier, |s, _, cx| {
            let mut changed = false;
            if let Some(slug) = task(&s.view).map(|t| t.slug.clone())
                && let Some(chat) = s.chats.tasks.get_mut(&slug)
            {
                chat.transcript.remeasure_markdown_image_rows(&chat.entries);
                changed = true;
            }
            if let Some(slug) = s.active_side_chat_session().map(|t| t.slug.clone())
                && let Some(chat) = s.chats.tasks.get_mut(&slug)
            {
                chat.transcript.remeasure_markdown_image_rows(&chat.entries);
                changed = true;
            }
            if changed {
                cx.notify();
            }
        })
        .detach();
        let search_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder(t("Search messages in this session…", "搜索当前会话消息…"))
        });
        cx.subscribe_in(&search_input, w, |s, _, event, _, cx| {
            match event {
                InputEvent::Change => {
                    s.update_chat_search(0, cx);
                    if s.chats.search_open {
                        s.search_connected_history(cx);
                    }
                }
                InputEvent::PressEnter { shift, .. } => {
                    s.update_chat_search(if *shift { -1 } else { 1 }, cx);
                }
                _ => {}
            }
            cx.notify();
        })
        .detach();
        let model_search_input = cx.new(|cx| {
            InputState::new(w, cx).placeholder(t("Search model name or ID…", "搜索模型名称或 ID…"))
        });
        cx.subscribe_in(
            &model_search_input,
            w,
            |s, _, event, window, cx| match event {
                InputEvent::Change => {
                    if let Some(popover) = s.chats.model_popover_view.borrow().clone() {
                        let _ = popover.update(cx, |_, cx| cx.notify());
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    s.select_first_filtered_model_in_popover(window, cx);
                }
                _ => {}
            },
        )
        .detach();
        let scratch_notes = ScratchNotesState::new(w, cx);
        Self {
            input,
            side_input,
            tasks: HashMap::new(),
            connected_states: None,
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
            model_popover_view: std::cell::RefCell::new(None),
            model_search_input,
            search_input,
            search: Default::default(),
            search_jump_seq: 0,
            scratch_notes,
            dock_heights: [std::cell::Cell::new(134.), std::cell::Cell::new(120.)],
        }
    }

    pub(super) fn dock_height(&self, surface: ChatSurface) -> f32 {
        self.dock_heights[surface.index()].get()
    }

    pub(super) fn set_dock_height(
        &self,
        surface: ChatSurface,
        height: f32,
        max_height: f32,
    ) -> bool {
        let clamped = height.clamp(64., max_height.max(64.));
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
        self.search.row_state(row_index)
    }

    pub(super) fn reset_search(&mut self) {
        self.search_open = false;
        self.clear_search();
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
        match self.session_status(task) {
            SessionStatus::Approval => tf!("Needs approval · {}", "待审批 · {}", task.name),
            SessionStatus::Question => tf!("Needs answer · {}", "待回答 · {}", task.name),
            SessionStatus::Running => tf!("Generating · {}", "生成中 · {}", task.name),
            _ => task.name.clone(),
        }
    }

    pub(in crate::ui) fn member_status_flags(&self, slug: &str) -> (bool, bool, bool, bool) {
        let Some(chat) = self.tasks.get(slug) else {
            return (false, false, false, false);
        };
        (
            !chat.core.permissions().is_empty(),
            !chat.core.questions().is_empty(),
            chat.has_unread_error(),
            chat.unread_completed_at.is_some(),
        )
    }

    pub(super) fn session_status(&self, task: &Conversation) -> SessionStatus {
        if let Some(states) = &self.connected_states {
            return states
                .get(&task.slug)
                .map_or(SessionStatus::Offline, |state| state.session_status());
        }
        let queued = self
            .queues
            .as_ref()
            .is_ok_and(|q| q.get(&task.slug).is_some());
        match self.tasks.get(&task.slug) {
            Some(chat) => chat.status(queued),
            None if queued => SessionStatus::Queued,
            None => SessionStatus::Offline,
        }
    }

    pub(super) fn unread_at(&self, slug: &str) -> Option<chrono::DateTime<chrono::Local>> {
        if let Some(states) = &self.connected_states {
            return states.get(slug).filter(|state| state.unread)?.updated_at;
        }
        self.tasks
            .get(slug)
            .and_then(|chat| chat.unread_completed_at)
    }

    pub(super) fn mark_error_read(&mut self, slug: &str) -> bool {
        self.tasks.get_mut(slug).is_some_and(Chat::mark_error_read)
    }

    pub(super) fn last_activity_at(&self, slug: &str) -> Option<chrono::DateTime<chrono::Local>> {
        if let Some(states) = &self.connected_states {
            return states.get(slug)?.updated_at;
        }
        self.tasks.get(slug).and_then(|chat| chat.last_activity_at)
    }

    pub(super) fn pending_queue_summary(
        &self,
        library: &Library,
        active_target: Option<&PendingTarget>,
        secondary_active_target: Option<&PendingTarget>,
        unread_group_mentions: &BTreeSet<Uuid>,
    ) -> Option<PendingQueueSummary> {
        select_pending_queue(
            library,
            active_target,
            secondary_active_target,
            unread_group_mentions,
            |session| {
                let status = self.session_status(session);
                match status {
                    SessionStatus::Approval | SessionStatus::Question | SessionStatus::Failed => {
                        Some((status, self.last_activity_at(&session.slug)))
                    }
                    SessionStatus::Unread => Some((
                        status,
                        self.unread_at(&session.slug)
                            .or_else(|| self.last_activity_at(&session.slug)),
                    )),
                    SessionStatus::Running => Some((status, self.last_activity_at(&session.slug))),
                    _ => None,
                }
            },
        )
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
            && chat.core.phase == Phase::Saving
        {
            if let Some(error) = error {
                let message = tf!(
                    "Failed to save ACP session. {error}",
                    "保存 ACP 会话失败。{error}"
                );
                self.fail_cli_job(slug, &message);
                if let Some(chat) = self.tasks.get_mut(slug) {
                    chat.disconnect(message);
                }
            } else {
                chat.core.phase = Phase::Idle;
                chat.restore_mode(mode);
                chat.drive_defaults();
                self.drive_cli_job(slug);
                if let Some(chat) = self.tasks.get_mut(slug) {
                    if chat.core.phase == Phase::Idle
                        && chat.send_on_connect(&mut self.queues, slug)
                    {
                        chat.sync_transcript_running(true);
                    }
                    return chat.core.phase == Phase::Idle && chat.entries.is_empty();
                }
            }
        }
        false
    }

    pub fn permission_mode_saved(&mut self, slug: &str, generation: Uuid, error: Option<String>) {
        let mut failed = None;
        if let Some(chat) = self.tasks.get_mut(slug)
            && chat.generation == generation
            && chat.core.phase == Phase::SwitchingMode
        {
            chat.core.phase = Phase::Idle;
            if let Some(error) = error {
                let message = tf!(
                    "Permission mode switched, but failed to save. {error}",
                    "权限模式已切换，但保存失败。{error}"
                );
                chat.set_error(message.clone());
                failed = Some(message);
            }
        }
        if let Some(message) = failed {
            self.fail_cli_job(slug, &message);
        } else {
            if let Some(chat) = self.tasks.get_mut(slug) {
                chat.drive_defaults();
                if chat.core.phase == Phase::Idle && chat.send_on_connect(&mut self.queues, slug) {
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
        if chat.core.phase == Phase::Idle {
            chat.drive_defaults();
        }
    }

    pub fn archive(&mut self, slug: &str) {
        self.tasks.remove(slug);
    }

    pub fn reset_preserving_drafts(&mut self, slug: &str) {
        let Some(old) = self.tasks.remove(slug) else {
            return;
        };
        if old.draft_attachments.is_empty() {
            return;
        }
        let next = Chat {
            draft_attachments: old.draft_attachments,
            ..Chat::default()
        };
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

const CHAT_EVENT_SLICE_BUDGET: Duration = Duration::from_millis(4);
const CHAT_EVENT_SLICE_MAX: usize = 64;
const CHAT_EVENT_YIELD_INTERVAL: Duration = Duration::from_millis(4);

fn should_yield_chat_event_slice(slice_events: usize, slice_elapsed: Duration) -> bool {
    slice_events >= CHAT_EVENT_SLICE_MAX || slice_elapsed >= CHAT_EVENT_SLICE_BUDGET
}

async fn drain_chat_events(
    this: WeakEntity<Workspace>,
    slug: String,
    generation: Uuid,
    events: async_channel::Receiver<Delivery>,
    cx: &mut gpui::AsyncWindowContext,
) {
    let mut slice_started = Instant::now();
    let mut slice_events = 0usize;
    loop {
        let first = match events.try_recv() {
            Ok(delivery) => delivery,
            Err(async_channel::TryRecvError::Empty) => {
                let before_wait = Instant::now();
                let Ok(delivery) = events.recv().await else {
                    break;
                };
                if before_wait.elapsed() >= Duration::from_millis(1) {
                    slice_started = Instant::now();
                    slice_events = 0;
                }
                delivery
            }
            Err(async_channel::TryRecvError::Closed) => break,
        };
        if slice_events == 0 {
            slice_started = Instant::now();
        }
        let keep_going = this
            .update_in(cx, |s, w, cx| {
                s.deliver_chat(&slug, generation, first, w, cx);
                slice_events += 1;
                while !should_yield_chat_event_slice(slice_events, slice_started.elapsed()) {
                    let Ok(next) = events.try_recv() else {
                        break;
                    };
                    s.deliver_chat(&slug, generation, next, w, cx);
                    slice_events += 1;
                }
            })
            .is_ok();
        if !keep_going {
            break;
        }
        if should_yield_chat_event_slice(slice_events, slice_started.elapsed()) {
            cx.background_executor()
                .timer(CHAT_EVENT_YIELD_INTERVAL)
                .await;
            slice_started = Instant::now();
            slice_events = 0;
        }
    }
}

impl Workspace {
    pub(super) fn request_flow(
        &mut self,
        prompt: String,
        title: String,
        cx: &mut Context<Self>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<String, String>>, &'static str> {
        let task = task(&self.view)
            .filter(|t| t.is_open() && t.is_regular())
            .ok_or(t(
                "Open or create a regular chat first",
                "请先打开或新建一个普通会话",
            ))?;
        if self.form.is_some()
            || self.is_processing()
            || !self.settings.can_use_provider(task.agent)
        {
            return Err(t(
                "Chat unavailable. Check the provider and workspace.",
                "当前会话暂不可用，请检查供应商和工作区状态",
            ));
        }
        let chat = self
            .chats
            .tasks
            .get_mut(&task.slug)
            .ok_or(t("Connect to a chat first", "请先连接会话"))?;
        if chat.core.phase != Phase::Idle
            || chat.cli_job.is_some()
            || chat.pending_fork.is_some()
            || self
                .chats
                .queues
                .as_ref()
                .is_ok_and(|queues| queues.get(&task.slug).is_some())
        {
            return Err(t(
                "Use an idle chat to generate a flowchart",
                "请在空闲会话中生成流程图",
            ));
        }
        if !chat.start_prompt_with_display(
            prompt,
            title.clone(),
            Attachments::default(),
            Vec::new(),
            None,
            None,
        ) {
            return Err(t(
                "Could not request a flowchart. Check the chat connection.",
                "流程图请求发送失败，请检查会话连接",
            ));
        }
        let (sender, receiver) = tokio::sync::oneshot::channel();
        chat.flow_reply = Some(sender);
        chat.follow_reply();
        chat.sync_transcript();
        if task.can_configure()
            && let Some(tx) = &self.tx
        {
            let name = matches!(task.name.as_str(), "新会话" | "New session" | "New chat")
                .then(|| derive_title(&title));
            let _ = tx.send(Command::CommitDraft(task.slug.clone(), name));
        }
        cx.notify();
        Ok(receiver)
    }

    pub(super) fn active_side_chat_session(&self) -> Option<&Conversation> {
        let slug = self.panels.active_side_chat.as_deref()?;
        self.view
            .library
            .workspace()?
            .sessions
            .iter()
            .find(|session| {
                session.slug == slug
                    && !session.archived
                    && (session.side_chat || session.is_group_member())
            })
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
        if self.active_machine.is_some() {
            return false;
        }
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

    pub(super) fn is_session_actively_viewed(&self, slug: &str, window: &Window) -> bool {
        !self.settings.open
            && self.form.is_none()
            && window.is_window_active()
            && self.is_session_visible(slug)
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
        let next_acp = self.active_side_chat_session().and_then(|s| s.acp.clone());
        let should_hydrate =
            next_acp.is_some()
                && !self.ui_state.background_sessions.contains_key(&slug)
                && self.chats.tasks.get(&slug).is_none_or(|chat| {
                    chat.core.phase == Phase::Offline && chat.entries.is_empty()
                });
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
                    if !self.settings.open {
                        chat.mark_error_read();
                    }
                }
                if !self.settings.open {
                    self.notices.mark_read_for_session(&slug);
                    crate::notify::clear_session_toasts(&slug);
                }
            }
            if self.view.work_dir.is_some() {
                self.open_chat(&slug, w, cx);
            }
        }
    }

    pub(super) fn extract_session_context_summary(&self, slug: &str) -> String {
        let Some(chat) = self.chats.tasks.get(slug) else {
            return String::new();
        };
        let mut snippets: Vec<String> = Vec::new();
        for entry in chat.entries.iter().rev() {
            let Entry::Message(role, _, text, _) = entry else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let speaker = match role {
                RoleInChat::User => t("User", "用户"),
                RoleInChat::Agent => t("Assistant", "助手"),
                RoleInChat::Thought => continue,
            };
            let clipped = if trimmed.chars().count() > 600 {
                let head: String = trimmed.chars().take(600).collect();
                format!("{head}…")
            } else {
                trimmed.to_owned()
            };
            snippets.push(format!("{speaker}: {clipped}"));
            if snippets.len() >= 10 {
                break;
            }
        }
        snippets.reverse();
        let mut out = snippets.join("\n\n");
        const MAX_BYTES: usize = 8000;
        if out.len() > MAX_BYTES {
            out.truncate(out.floor_char_boundary(MAX_BYTES));
            out.push('…');
        }
        out
    }

    pub(super) fn is_chat_landing(&self, task: &Conversation) -> bool {
        let chat = self.chats.tasks.get(&task.slug);
        let phase = chat.map_or(&Phase::Offline, |chat| &chat.core.phase);
        let saved = task.acp.as_ref().or_else(|| {
            chat.and_then(|chat| {
                chat.session
                    .as_ref()
                    .filter(|_| chat.restore != Some(acp::Restore::Unavailable))
            })
        });
        let visible_chat = chat.filter(|chat| {
            !phase.is_opening()
                || matches!(phase, Phase::LoadingConfig | Phase::Saving)
                || chat.showing_cache
        });
        let empty_entries = visible_chat.is_none_or(|chat| chat.transcript.list.item_count() == 0);
        let landing_latched = chat.is_some_and(|chat| chat.landing_latched.get());
        let restoring = !landing_latched
            && empty_entries
            && saved.is_some()
            && (*phase == Phase::Offline || phase.is_opening());
        empty_entries && !restoring
    }

    pub(super) fn active_memory_pill(
        &self,
        id: &'static str,
        bot_ids: Vec<Uuid>,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if self.connection.is_some() {
            return None;
        }
        let project = self.view.library.project().filter(|p| !p.scratch);
        let project_info = project.map(|p| (p.name(), p.memory_key()));
        let mut unique_bots = Vec::new();
        for bid in bot_ids {
            if let Some(bot) = self.view.library.global_bot(bid)
                && !unique_bots.iter().any(|(existing, _)| *existing == bid)
            {
                unique_bots.push((bid, bot.name.clone()));
            }
        }
        let layers = 1 + usize::from(project_info.is_some()) + usize::from(!unique_bots.is_empty());
        let label = tf!("Memory · {layers}", "记忆 · {layers}层");
        let trigger = Button::new(id)
            .ghost()
            .xsmall()
            .h(px(26.))
            .px_2p5()
            .rounded_full()
            .bg(surfaces.over.opacity(0.65))
            .border_1()
            .border_color(surfaces.line)
            .cursor_pointer()
            .accessibility_label(label.clone())
            .tooltip(t(
                "View active memory layers (global, project, Bot)",
                "查看当前生效的多级记忆（全局 / 项目 / 在场 Bot）",
            ))
            .child(
                row()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(surfaces.soft)
                    .child(
                        Icon::new(gpui::assets::IconName::Brain)
                            .with_size(px(12.))
                            .text_color(surfaces.sub),
                    )
                    .child(label),
            );

        let weak = cx.weak_entity();
        let data_dir = self.ui_state_dir.clone();
        let pop_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let frosted = self.settings.appearance.frosted_glass;
        Some(
            Popover::new(SharedString::from(format!("{id}-popover")))
                .anchor(Anchor::TopRight)
                .offset(px(6.))
                .p_0()
                .w(px(360.))
                .bg(pop_bg)
                .rounded(px(14.))
                .border_1()
                .border_color(line)
                .shadow(shadow)
                .trigger(trigger)
                .content(move |_, _, cx| {
                    let surfaces = Surfaces::for_mode(frosted, cx);
                    let store = crate::memory::MemoryStore::new(&data_dir);
                    let scope_card =
                        |title: String,
                         scope: crate::memory::MemoryScope,
                         max_items: usize,
                         empty_text: &'static str,
                         weak: WeakEntity<Workspace>| {
                            let entries = store
                                .load(&scope)
                                .map(|doc| doc.entries)
                                .unwrap_or_default();
                            let count = entries.len();
                            let scope_id = match &scope {
                                crate::memory::MemoryScope::Global => "global".to_owned(),
                                crate::memory::MemoryScope::Project(k) => format!("proj-{k}"),
                                crate::memory::MemoryScope::Bot(id) => format!("bot-{id}"),
                            };
                            let manage_scope = scope.clone();
                            col()
                                .w_full()
                                .p_2p5()
                                .gap_1p5()
                                .rounded(px(10.))
                                .bg(surfaces.card)
                                .border_1()
                                .border_color(surfaces.line)
                                .child(
                                    row()
                                        .w_full()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            row()
                                                .gap_1p5()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(cx.theme().foreground)
                                                        .truncate()
                                                        .child(title),
                                                )
                                                .child(
                                                    div()
                                                        .px_1p5()
                                                        .rounded_full()
                                                        .bg(surfaces.over)
                                                        .text_size(px(10.))
                                                        .text_color(surfaces.mut_fg)
                                                        .child(count.to_string()),
                                                ),
                                        )
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "mem-pop-manage-{count}-{scope_id}"
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .label(t("Manage", "管理"))
                                            .on_click(move |_, w, cx| {
                                                let target = manage_scope.clone();
                                                let _ = weak.update(cx, |s, cx| {
                                                    s.click(
                                                        Click::Form(Form::Memory { scope: target }),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        ),
                                )
                                .when(entries.is_empty(), |c| {
                                    c.child(
                                        div()
                                            .text_xs()
                                            .text_color(surfaces.mut_fg)
                                            .child(empty_text),
                                    )
                                })
                                .children(entries.into_iter().take(max_items).map(|entry| {
                                    div()
                                        .w_full()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.))
                                        .bg(surfaces.over.opacity(0.6))
                                        .text_xs()
                                        .text_color(surfaces.soft)
                                        .truncate()
                                        .child(entry.content)
                                }))
                        };
                    let mut body = col().w_full().p_3().gap_2().child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(t("Active Memory Layers", "当前线程生效记忆")),
                    );
                    body = body.child(scope_card(
                        t("Global Memory", "第 1 层 · 全局记忆").to_owned(),
                        crate::memory::MemoryScope::Global,
                        3,
                        t("No global memories yet", "暂无全局记忆"),
                        weak.clone(),
                    ));
                    if let Some((proj_name, proj_key)) = &project_info {
                        body = body.child(scope_card(
                            tf!("Project · {proj_name}", "第 2 层 · 项目（{proj_name}）"),
                            crate::memory::MemoryScope::Project(proj_key.clone()),
                            3,
                            t("No project memories yet", "当前项目暂无记忆"),
                            weak.clone(),
                        ));
                    } else {
                        body = body.child(
                            div()
                                .px_2p5()
                                .py_2()
                                .rounded(px(10.))
                                .bg(surfaces.over.opacity(0.5))
                                .border_1()
                                .border_color(surfaces.line)
                                .text_xs()
                                .text_color(surfaces.sub)
                                .child(t(
                                    "Global chat space does not load repository memories.",
                                    "全局对话空间不会混入任何项目记忆。",
                                )),
                        );
                    }
                    for (bid, bname) in &unique_bots {
                        body = body.child(scope_card(
                            tf!("Bot · {bname}", "第 3 层 · Bot（{bname}）"),
                            crate::memory::MemoryScope::Bot(*bid),
                            2,
                            t("No Bot memories yet", "该 Bot 暂无专属记忆"),
                            weak.clone(),
                        ));
                    }
                    scroll_edges::VerticalScroll::new(body.id("active-memory-popover-scroll"))
                        .max_h(px(420.))
                        .scrollbar()
                })
                .into_any_element(),
        )
    }

    pub(super) fn start_bot_consult(
        &mut self,
        parent_slug: &str,
        bot_id: Uuid,
        question: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bot) = self.view.library.global_bot(bot_id).cloned() else {
            return;
        };
        if !self.settings.can_use_provider(bot.agent) {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "{} is currently unavailable. Check Providers settings.",
                    "{} 当前不可用，请在供应商设置中检查。",
                    bot.agent.name()
                ),
                cx,
            );
            return;
        }
        let Some((_, workspace, parent)) = self.view.library.session_workspace(parent_slug) else {
            return;
        };
        let ws_id = workspace.id.clone();
        let parent_name = parent.name.clone();
        let excerpt = self.extract_session_context_summary(parent_slug);
        let draft = if excerpt.trim().is_empty() {
            tf!(
                "[Consult · From \"{parent_name}\"]\n\n{question}",
                "[即席会诊 · 来自会话「{parent_name}」]\n\n{question}"
            )
        } else {
            tf!(
                "[Consult · From \"{parent_name}\"]\n\n{excerpt}\n\n---\n{question}",
                "[即席会诊 · 来自会话「{parent_name}」]\n\n{excerpt}\n\n---\n{question}"
            )
        };
        let existing = workspace
            .sessions
            .iter()
            .find(|s| {
                !s.archived
                    && s.side_chat
                    && s.helper_for.as_deref() == Some(parent_slug)
                    && s.bot_id == Some(bot_id)
            })
            .map(|s| s.slug.clone());
        if let Some(existing_slug) = existing {
            self.open_side_chat_session(&existing_slug, true, w, cx);
            self.set_side_input_text(&draft, true, w, cx);
            self.push_notice(
                notices::NoticeLevel::Info,
                tf!(
                    "Opened consult with @{} in Collaboration panel",
                    "已在右侧协作面板唤起 @{} 会诊",
                    bot.name
                ),
                cx,
            );
            cx.notify();
            return;
        }
        if self.pending_command.is_some() || self.tx.is_none() {
            return;
        }
        let consult_slug = format!("chat-{}", Uuid::new_v4().simple());
        self.prefill_side_chat_draft(&consult_slug, &draft, cx);
        self.panels.pending_focus_side_chat = Some(consult_slug.clone());
        self.run(
            Command::RunGlobalBot(
                ws_id,
                bot_id,
                consult_slug.clone(),
                SessionLaunch::Helper {
                    parent: parent_slug.to_owned(),
                    allow_delegation: false,
                    side_chat: true,
                },
            ),
            cx,
        );
        if self.pending_command.is_none() {
            self.panels.pending_focus_side_chat = None;
            self.clear_prefilled_side_chat_draft(&consult_slug, cx);
        } else {
            self.push_notice(
                notices::NoticeLevel::Info,
                tf!(
                    "Summoning @{} in Collaboration panel (current chat stays 1v1)",
                    "正在右侧唤起 @{} 即席会诊（当前会话保持单聊）",
                    bot.name
                ),
                cx,
            );
        }
    }

    pub(super) fn match_bot_consult<'a>(
        &'a self,
        text: &'a str,
        current_bot: Option<Uuid>,
    ) -> Option<(Uuid, String)> {
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix('@')?;
        let mut best: Option<(&Bot, &str)> = None;
        for bot in &self.view.library.global_bots {
            if current_bot == Some(bot.id) {
                continue;
            }
            let name = bot.name.as_str();
            if let Some(after) = rest.get(name.len()..)
                && rest
                    .get(..name.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(name))
                && after.chars().next().is_some_and(char::is_whitespace)
                && best.is_none_or(|(prev, _)| name.len() > prev.name.len())
            {
                best = Some((bot, after.trim()));
            }
        }
        let (bot, question) = best?;
        (!question.is_empty()).then(|| (bot.id, question.to_owned()))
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
        if session.archived || !(session.side_chat || session.is_group_member()) {
            return;
        }
        let same_workspace = self
            .view
            .library
            .workspace()
            .is_some_and(|active| active.id == workspace.id);
        if !same_workspace {
            if session.is_group_member()
                && let Some(group_id) = self.view.library.member_group(slug).map(|g| g.id)
            {
                self.panels.active_side_chat = Some(slug.to_owned());
                self.panels.select(SideTab::SideChat);
                self.set_right_open(true, w, cx);
                self.run(Command::SelectGroup(Some(group_id)), cx);
                return;
            }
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
        let next_acp = self.active_side_chat_session().and_then(|s| s.acp.clone());
        let should_hydrate =
            next_acp.is_some()
                && !self.ui_state.background_sessions.contains_key(slug)
                && self.chats.tasks.get(slug).is_none_or(|chat| {
                    chat.core.phase == Phase::Offline && chat.entries.is_empty()
                });
        if should_hydrate && let Some(saved) = &next_acp {
            self.hydrate_cached_chat(slug, saved, cx);
        }
        let draft = {
            let chat = self.chats.tasks.entry(slug.to_owned()).or_default();
            if self.form.is_none() {
                chat.unread_completed_at = None;
                if !self.settings.open {
                    chat.mark_error_read();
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
        if self.view.work_dir.is_some() {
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

    pub(super) fn open_next_pending(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.is_processing()
            || self.settings.open
            || self.form.as_ref().is_some_and(Form::is_modal)
        {
            return;
        }
        let Some(summary) = self.pending_queue_summary() else {
            return;
        };
        self.panels.expanded = false;
        self.open_pending_target(summary.next.target, w, cx);
    }

    pub(super) fn open_pending_target(
        &mut self,
        target: PendingTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            PendingTarget::Session(slug) => {
                if let Some((_, _, session)) = self.view.library.session_workspace(&slug)
                    && session.is_scheduled()
                {
                    self.open_schedule_session(slug, w, cx);
                } else {
                    self.open_session_target(slug, w, cx);
                }
            }
            PendingTarget::Group(group_id) => {
                if self.settings.open {
                    self.close_settings(w, cx);
                }
                if self.form.is_some() || self.form_backdrop.is_some() {
                    self.clear_forms(w, cx);
                }
                self.panels.expanded = false;
                self.run(Command::SelectGroup(Some(group_id)), cx);
            }
        }
    }

    pub(super) fn pending_queue_summary(&self) -> Option<PendingQueueSummary> {
        let active_target = if self.in_schedule_view() {
            None
        } else if let Some(group_id) = self.view.library.selected_group() {
            Some(PendingTarget::Group(group_id))
        } else {
            self.view
                .library
                .session()
                .map(|s| PendingTarget::Session(s.slug.clone()))
        };
        let secondary_active_target = (self.panels.open
            && self.active_side_tab() == Some(SideTab::SideChat))
        .then(|| {
            self.active_side_chat_session()
                .map(|s| PendingTarget::Session(s.slug.clone()))
        })
        .flatten();
        self.chats.pending_queue_summary(
            &self.view.library,
            active_target.as_ref(),
            secondary_active_target.as_ref(),
            &self.ui_state.unread_group_mentions,
        )
    }

    pub(super) fn open_session_target(
        &mut self,
        slug: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connection.is_none()
            && let Some((_, workspace, session)) = self.view.library.session_workspace(&slug)
            && !session.archived
            && (session.side_chat || session.is_group_member())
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

    fn send_chat_input_for(
        &mut self,
        surface: ChatSurface,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let text = self.chat_surface_input(surface).read(cx).value();
        let has_payload = !text.trim().is_empty() || !chat.draft_attachments.is_empty();
        let steer_input = has_payload
            && !text.contains("[skill:")
            && self.settings.general.send_key == SendKey::Enter
            && chat.can_steer(task.agent)
            && !task.draft;
        let steer_queued = !has_payload
            && chat.can_steer(task.agent)
            && !task.draft
            && self
                .chats
                .pending_messages(&task.slug)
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
        if !chat.can_steer(task.agent) || task.draft {
            return;
        }
        let has_queued = self
            .chats
            .pending_messages(&task.slug)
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
        self.search_connected_history(cx);
        self.chats.search_input.focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub(super) fn close_chat_search(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.chats.reset_search();
        if let Some(chat) = self.connected_chat() {
            chat.update(cx, |view, cx| view.search_history(String::new(), cx));
        }
        self.chats.input.focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    fn render_chat_search_bar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let query_empty = self.chats.search.query.is_empty();
        let total = self.chats.search.total();
        let focused = self.chats.search_input.focus_handle(cx).is_focused(window);
        let status = if query_empty {
            String::new()
        } else if total == 0 && self.chats.search.pending.is_some() {
            t("Searching…", "搜索中…").to_owned()
        } else if total == 0 {
            t("No matches", "无匹配").to_owned()
        } else {
            format!("{} / {total}", self.chats.search.cursor + 1)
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
                            .aria_label(t("Search messages in this session", "搜索当前会话消息")),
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
                        .tooltip(t("Previous (Shift+Enter)", "上一条（Shift+Enter）"))
                        .accessibility_label(t("Previous match", "上一条匹配"))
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
                        .tooltip(t("Next (Enter)", "下一条（Enter）"))
                        .accessibility_label(t("Next match", "下一条匹配"))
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
                        .tooltip(t("Close search (Esc)", "关闭搜索（Esc）"))
                        .accessibility_label(t("Close search", "关闭搜索"))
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
            && chat.core.phase == Phase::Prompting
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
            && chat.core.phase == Phase::Prompting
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
            && chat.core.phase == Phase::Prompting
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
                && self.chats.tasks.get(next).is_none_or(|chat| {
                    chat.core.phase == Phase::Offline && chat.entries.is_empty()
                });
            if should_hydrate && let Some(saved) = &next_acp {
                self.hydrate_cached_chat(next, saved, cx);
            }
            let chat = self.chats.tasks.entry(next.clone()).or_default();
            if self.form.is_none() {
                chat.unread_completed_at = None;
                if !self.settings.open {
                    chat.mark_error_read();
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
        self.chats.reset_search();
        next.is_some()
    }

    fn chat_host(&self, slug: &str) -> Option<acp::ChatHost> {
        acp::ChatHost::new(&self.view.library, self.cli_dir.as_deref()?, slug)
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
        if file_len <= cache::SYNC_LOAD_MAX_BYTES {
            let has_images = cache::has_user_images(reply_timing_dir.as_deref(), slug);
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
                        chat.core.phase,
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
        let is_antigravity = self
            .view
            .library
            .sessions()
            .find(|task| task.slug == slug)
            .is_some_and(|task| task.agent == Agent::AntigravityChat);
        let Some(chat) = self.chats.tasks.get_mut(slug) else {
            return;
        };
        if !is_antigravity {
            chat.subagent_poll = None;
            chat.subagent_poll_generation = Uuid::nil();
            chat.subagent_poll_key = (0, 0, 0, false);
            return;
        }
        let queries = chat.antigravity_invoke_queries();
        let bg_task_ids: HashSet<String> = chat
            .active_background_tasks()
            .into_iter()
            .map(|t| t.task_id)
            .collect();
        let pending_steers = chat.pending_steer_queries();
        let discover_bg_tasks = chat.should_discover_antigravity_background_tasks();
        let Some(session_id) = chat.antigravity_session_id() else {
            chat.subagent_poll = None;
            chat.subagent_poll_key = (0, 0, 0, false);
            return;
        };
        let poll_key = (
            queries.len(),
            bg_task_ids.len(),
            pending_steers.len(),
            discover_bg_tasks,
        );
        let needs_sync = chat.needs_subagent_sync(&queries)
            || !bg_task_ids.is_empty()
            || !pending_steers.is_empty()
            || discover_bg_tasks;
        if !needs_sync {
            chat.subagent_poll = None;
            chat.subagent_poll_generation = Uuid::nil();
            chat.subagent_poll_key = poll_key;
            return;
        }
        let generation = chat.generation;
        if chat.subagent_poll.is_some()
            && chat.subagent_poll_generation == generation
            && chat.subagent_poll_key == poll_key
        {
            return;
        }
        chat.subagent_poll_generation = generation;
        chat.subagent_poll_key = poll_key;
        let slug_owned = slug.to_owned();
        chat.subagent_poll = Some(cx.spawn(async move |this, cx| {
            let mut active_queries = queries;
            let mut active_bg_ids = bg_task_ids;
            let mut active_steers = pending_steers;
            let mut active_discover_bg = discover_bg_tasks;
            loop {
                let sid = session_id.clone();
                let qs = active_queries.clone();
                let tids = active_bg_ids.clone();
                let steers = active_steers.clone();
                let discover_bg = active_discover_bg;
                let (resolved, live_sync) = cx
                    .background_executor()
                    .spawn(async move {
                        let subagents = if qs.is_empty() {
                            HashMap::new()
                        } else {
                            transcript::subagents::resolve_antigravity_subagents(&sid, &qs)
                        };
                        let live = if tids.is_empty() && steers.is_empty() && !discover_bg {
                            background_tasks::AntigravityLiveSyncResult::default()
                        } else {
                            background_tasks::resolve_antigravity_live_sync(
                                &sid,
                                &tids,
                                discover_bg,
                                &steers,
                            )
                        };
                        (subagents, live)
                    })
                    .await;
                let next_work = this
                    .update(cx, |s, cx| {
                        let chat = s
                            .chats
                            .tasks
                            .get_mut(&slug_owned)
                            .filter(|chat| chat.generation == generation)?;
                        let mut changed_ids = HashSet::new();
                        for (id, next) in resolved {
                            if chat.subagent_states.get(&id) != Some(&next) {
                                chat.subagent_states.insert(id.clone(), next);
                                changed_ids.insert(id);
                            }
                        }
                        let mut ui_changed = !changed_ids.is_empty();
                        if !changed_ids.is_empty() {
                            for row in chat
                                .transcript
                                .rows_containing_tools(&chat.entries, &changed_ids)
                            {
                                chat.transcript.invalidate_search(row);
                                chat.transcript.list.remeasure_items(row..row + 1);
                            }
                        }
                        for (task_id, info) in live_sync.tasks {
                            if chat.background_tasks.transcript_states.get(&task_id) != Some(&info)
                            {
                                chat.background_tasks
                                    .transcript_states
                                    .insert(task_id, info);
                                ui_changed = true;
                            }
                        }
                        let mut confirmed_notifications = Vec::new();
                        for entry in live_sync.confirmed_steers {
                            if let Some(notification) = chat.confirm_steer_early(entry) {
                                if let Some(id) = notification {
                                    confirmed_notifications.push(id);
                                }
                                if let Some(row) = chat.transcript.row_for_entry(entry) {
                                    chat.transcript.list.remeasure_items(row..row + 1);
                                }
                                ui_changed = true;
                            }
                        }
                        if !confirmed_notifications.is_empty()
                            && let Ok(queues) = &mut s.chats.queues
                        {
                            for id in confirmed_notifications {
                                let _ = queues.confirm_notification(&slug_owned, id);
                            }
                        }
                        if ui_changed || !chat.visible_background_tasks().is_empty() {
                            cx.notify();
                        }
                        let latest_queries = chat.antigravity_invoke_queries();
                        let latest_bg_ids: HashSet<String> = chat
                            .active_background_tasks()
                            .into_iter()
                            .map(|t| t.task_id)
                            .collect();
                        let latest_steers = chat.pending_steer_queries();
                        let latest_discover_bg =
                            chat.should_discover_antigravity_background_tasks();
                        let latest_key = (
                            latest_queries.len(),
                            latest_bg_ids.len(),
                            latest_steers.len(),
                            latest_discover_bg,
                        );
                        chat.subagent_poll_key = latest_key;
                        if chat.needs_subagent_sync(&latest_queries)
                            || !latest_bg_ids.is_empty()
                            || !latest_steers.is_empty()
                            || latest_discover_bg
                        {
                            Some((
                                latest_queries,
                                latest_bg_ids,
                                latest_steers,
                                latest_discover_bg,
                            ))
                        } else {
                            chat.subagent_poll = None;
                            None
                        }
                    })
                    .ok()
                    .flatten();
                let Some((next_qs, next_bgs, next_steers, next_discover_bg)) = next_work else {
                    break;
                };
                active_queries = next_qs;
                active_bg_ids = next_bgs;
                active_steers = next_steers;
                active_discover_bg = next_discover_bg;
                cx.background_executor()
                    .timer(Duration::from_millis(1000))
                    .await;
            }
        }));
    }

    pub(super) fn sync_session_extensions(&self, previous: &crate::store::Library) {
        for (slug, chat) in &self.chats.tasks {
            if let Some(connection) = chat.core.connection() {
                let selection = self.view.library.session_extensions(slug);
                if selection != previous.session_extensions(slug) {
                    connection.set_extensions(selection);
                }
            }
        }
    }

    pub(in crate::ui) fn sync_saved_session_config(&self, slug: &str) {
        if self.connection.is_some() {
            return;
        }
        let Some(tx) = &self.tx else {
            return;
        };
        let Some(task) = self
            .view
            .library
            .sessions()
            .find(|task| task.slug == slug && !task.archived)
        else {
            return;
        };
        let Some(chat) = self.chats.tasks.get(slug) else {
            return;
        };
        if !chat.core.phase.accepts_input()
            || !chat.pending_defaults.is_empty()
            || chat
                .cli_job
                .as_ref()
                .is_some_and(|job| !job.pending.is_empty())
        {
            return;
        }
        let next = chat
            .config()
            .saved_session_config(chat.fallback_model.as_ref());
        if !next.is_empty() && next != task.session_config {
            let _ = tx.send(Command::SaveSessionConfig(
                slug.to_owned(),
                task.agent,
                task.acp.clone(),
                next,
            ));
        }
    }

    pub(super) fn open_chat(&mut self, slug: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.connection.is_some() {
            return;
        }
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
        let mut task = crate::session_config::worker_task(
            &self.view.library,
            task,
            &self.settings.chat_defaults,
        );
        let slug = slug.to_owned();
        let actively_viewed = self.is_session_actively_viewed(&slug, w);
        let host = self.chat_host(&slug);
        let chat = self.chats.tasks.entry(slug.clone()).or_default();
        chat.background_idle_since = None;
        if chat.core.phase != Phase::Offline {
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
        let (mut core, events) =
            match acp::worker::open(task, dir, host, UiState::path(&self.ui_state_dir), resume) {
                Ok(opened) => opened,
                Err(error) => {
                    chat.disconnect(format!("{error:#}"));
                    if actively_viewed {
                        chat.mark_error_read();
                    }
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
        core.replies = std::mem::take(&mut chat.core.replies);
        chat.core = core;
        chat.clear_error();
        chat.injected_prompt = None;
        chat.connected_at = Some(chrono::Local::now());
        chat.active_turn = None;
        chat.flow_reply = None;
        chat.reply_keys = ReplyKeys::default();
        chat.reply_timings = None;
        chat.timing_error = None;
        chat.runtime_steering_supported = None;
        chat.pending_defaults.clear();
        chat.fallback_model = None;
        chat.previous_fallback_model = None;
        chat.applying_default = false;
        chat.defaults_enqueued = false;
        chat.replay_staging = None;
        chat.ready_buffer = None;
        if !using_cache {
            chat.showing_cache = false;
            chat.cache_session = None;
            chat.usage = acp::ContextUsage::default();
            chat.entries.clear();
            chat.steer_entries.clear();
            chat.activity_expanded.clear();
            chat.turn_timings.clear();
            chat.tools.clear();
            chat.subagent_states.clear();
            chat.subagent_poll = None;
            chat.subagent_poll_key = (0, 0, 0, false);
            chat.background_tasks.clear();
            chat.plan.clear();
            chat.reading = ReadingState::Following;
            chat.transcript = Transcript::default();
            Self::bind_transcript_scroll(&slug, &chat.transcript, cx);
        }
        let generation = Uuid::new_v4();
        chat.generation = generation;
        chat.subagent_poll = None;
        chat.subagent_poll_generation = Uuid::nil();
        chat.subagent_poll_key = (0, 0, 0, false);
        chat.attachment_import = None;
        self.sync_antigravity_subagents(&slug, cx);
        if resume.is_none() {
            // Cold open / session restore: accumulate all replay events, diffs, and
            // persisted image decodes inside a background ReplayBuffer so the GPUI UI
            // thread never stalls while recovering huge sessions.
            enum OpeningPacket {
                Forward(Delivery),
                HistoryLoaded,
                Ready {
                    session: acp::SavedSession,
                    restore: acp::Restore,
                    config: Option<Vec<SessionConfigOption>>,
                    buffer: Box<replay::ReplayBuffer>,
                    remaining: async_channel::Receiver<Delivery>,
                },
            }

            let (opening_tx, opening_rx) = async_channel::unbounded::<OpeningPacket>();
            let bg_slug = slug.clone();
            cx.background_executor()
                .spawn(async move {
                    let mut buffer = replay::ReplayBuffer::default();
                    while let Ok(delivery) = events.recv().await {
                        match delivery.record {
                            Record::Event(acp::Event::Update(update)) => match update.as_ref() {
                                SessionUpdate::ConfigOptionUpdate(_)
                                | SessionUpdate::AvailableCommandsUpdate(_) => {
                                    if opening_tx
                                        .send(OpeningPacket::Forward(Delivery {
                                            record: Record::Event(acp::Event::Update(update)),
                                            previous: delivery.previous,
                                        }))
                                        .await
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                                _ => buffer.apply_update(*update),
                            },
                            Record::Event(acp::Event::HistoryReply {
                                id,
                                completed_at,
                                elapsed,
                            }) => {
                                buffer.apply_history_reply(id, completed_at, elapsed);
                            }
                            Record::Event(acp::Event::Usage(usage)) => {
                                buffer.usage.merge(usage);
                            }
                            Record::Event(acp::Event::HistoryLoaded) => {
                                if !buffer.entries.is_empty()
                                    && opening_tx.send(OpeningPacket::HistoryLoaded).await.is_err()
                                {
                                    return;
                                }
                            }
                            Record::Event(acp::Event::Ready(session, restore, config)) => {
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
                            Record::Event(acp::Event::Disconnected(error)) => {
                                let _ = opening_tx
                                    .send(OpeningPacket::Forward(Delivery {
                                        record: Record::Event(acp::Event::Disconnected(error)),
                                        previous: delivery.previous,
                                    }))
                                    .await;
                                return;
                            }
                            other => {
                                if opening_tx
                                    .send(OpeningPacket::Forward(Delivery {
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
                                        c.generation == generation
                                            && c.core.phase == Phase::Connecting
                                    }) {
                                        chat.core.phase = Phase::LoadingConfig;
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
                                        Delivery {
                                            record: Record::Event(acp::Event::Ready(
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
                    drain_chat_events(this, slug, generation, live_events, cx).await;
                }
            })
            .detach();
        } else {
            // Rejoining a detached background worker: drain both replayed history
            // and in-flight current-turn bursts in bounded UI time slices so the
            // Windows message pump and frame redraws never starve.
            cx.spawn_in(w, async move |this, cx| {
                drain_chat_events(this, slug, generation, events, cx).await;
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
            if self.connection.is_none() {
                self.export_chat_to_file(target, w, cx);
            }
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
        if let ChatAction::Scratch(scratch_action) = action {
            self.handle_scratch_action(scratch_action, w, cx);
            return;
        }
        if self.connection.is_some()
            && !matches!(
                action,
                ChatAction::TriggerMention(_) | ChatAction::AddAttachments(..)
            )
        {
            self.connected_action(action, w, cx);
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
        if let ChatAction::ToggleBackgroundTasks(target) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.background_tasks.toggle();
                cx.notify();
            }
            return;
        }
        if let ChatAction::DismissBackgroundTasks(target) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                let active = chat.active_background_tasks();
                chat.background_tasks.dismiss_current(&active);
                cx.notify();
            }
            return;
        }
        if let ChatAction::PrefillStopBackgroundTask(target, surface, task_id) = action {
            let instruction = tf!(
                "Please call manage_task to terminate background task {task_id}",
                "请调用 manage_task 终止后台任务 {task_id}"
            );
            let input = self.chat_surface_input(surface).clone();
            let current = input.read(cx).value().to_string();
            let next_text = if current.trim().is_empty() {
                instruction
            } else {
                format!("{}\n{instruction}", current.trim_end())
            };
            input.update(cx, |i, cx| {
                references::restore(i, &next_text, w, cx);
                i.focus(w, cx);
            });
            if surface == ChatSurface::Side {
                self.persist_side_draft(cx);
            } else if task(&self.view).is_some_and(|t| t.slug == target) {
                self.persist_active_draft(cx);
            }
            cx.notify();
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
            | ChatAction::Question(s, ..)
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
        let actively_viewed = self.is_session_actively_viewed(&slug, w);
        let surface = self.surface_for_slug(&slug).unwrap_or(ChatSurface::Main);
        let input = self.chat_surface_input(surface).clone();
        if self.form.is_none() {
            self.notices.mark_read_for_session(&slug);
            if !self.settings.open
                && let Some(chat) = self.chats.tasks.get_mut(&slug)
            {
                chat.mark_error_read();
            }
        }
        let provider_available = if self.connection.is_some() {
            !self.connected_chat_busy(cx)
        } else {
            self.settings.can_use_provider(task.agent)
        };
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
        let is_steer_action = matches!(
            action,
            ChatAction::Steer(..) | ChatAction::Queued(_, _, _, QueuedAction::Steer)
        );
        if let ChatAction::Send(target, generation) = &action
            && surface == ChatSurface::Main
            && self.connection.is_none()
            && !task.is_group_member()
            && provider_available
            && target == &slug
            && self
                .chats
                .tasks
                .get(&slug)
                .is_some_and(|c| c.generation == *generation && c.core.phase.accepts_input())
        {
            let text = input.read(cx).value().to_string();
            let current_bot = task.bot_id;
            if let Some((consult_bot_id, question)) = self.match_bot_consult(&text, current_bot) {
                self.chats.popup.close();
                input.update(cx, |i, cx| i.set_value("", w, cx));
                if self.ui_state.set_draft(&slug, "") {
                    self.schedule_ui_state_save(cx);
                }
                self.start_bot_consult(&slug, consult_bot_id, question, w, cx);
                cx.notify();
                return;
            }
        }
        let chat = self.chats.tasks.entry(slug.clone()).or_default();
        match action {
            ChatAction::SetConfig(target, generation, id, value)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.core.phase == Phase::Idle =>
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
                        chat.previous_fallback_model =
                            Some(chat.fallback_model.replace(SavedConfigOption {
                                id: id.clone(),
                                value: value.clone(),
                            }));
                    }
                    chat.core.phase = if category == SessionConfigOptionCategory::Mode {
                        chat.requested_mode = Some(PermissionMode { id, value });
                        Phase::SwitchingMode
                    } else {
                        Phase::SwitchingModel
                    };
                    chat.clear_error();
                }
            }
            ChatAction::Steer(target, generation, from_input)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.can_steer(task_agent)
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
                        let scratch_dir = self
                            .connection
                            .is_none()
                            .then_some(self.ui_state_dir.as_path());
                        self.chats.scratch_notes.consume_staged_for_session(
                            &self.view.library,
                            &slug,
                            scratch_dir,
                        );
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
                    && chat.core.phase.accepts_input()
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
                if chat.core.phase.is_running() || queue.is_some() {
                    if task_draft {
                        return;
                    }
                    let mut next = queue.cloned().unwrap_or_default();
                    next.push_back(QueuedMessage {
                        id: Uuid::new_v4(),
                        text,
                        notification: false,
                        origin_turn: None,
                        steer_attempted: false,
                        attachments,
                    });
                    match &mut self.chats.queues {
                        Ok(queues) => {
                            if chat.queue_result(queues.replace(&slug, next)).is_some() {
                                attachments::keep(std::mem::take(&mut chat.draft_attachments));
                                chat.attachment_error = None;
                                let scratch_dir = self
                                    .connection
                                    .is_none()
                                    .then_some(self.ui_state_dir.as_path());
                                self.chats.scratch_notes.consume_staged_for_session(
                                    &self.view.library,
                                    &slug,
                                    scratch_dir,
                                );
                                input.update(cx, |i, cx| i.set_value("", w, cx));
                                if self.ui_state.set_draft(&slug, "") {
                                    self.ui_state_save_task = None;
                                    let _ = self.ui_state.save(&self.ui_state_dir);
                                }
                            }
                        }
                        Err(error) => chat.set_queue_error(Some(error.clone())),
                    }
                    if actively_viewed {
                        chat.mark_error_read();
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
                    format!("{}{}{text}", fork.context_prompt, fork_prompt_delimiter())
                } else {
                    text.clone()
                };
                if chat.start_prompt_with_display(
                    wire_text,
                    display,
                    attachments,
                    previews,
                    Some((Uuid::new_v4(), false)),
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
                    let scratch_dir = self
                        .connection
                        .is_none()
                        .then_some(self.ui_state_dir.as_path());
                    self.chats.scratch_notes.consume_staged_for_session(
                        &self.view.library,
                        &slug,
                        scratch_dir,
                    );
                    if self.ui_state.set_draft(&slug, "") {
                        self.ui_state_save_task = None;
                        let _ = self.ui_state.save(&self.ui_state_dir);
                    }
                    let next_title = if current_name == "新会话"
                        || current_name == "New session"
                        || current_name == "New chat"
                        || current_name.starts_with("快速会话 ")
                        || current_name.starts_with("Quick session ")
                        || current_name.starts_with("Quick chat ")
                    {
                        let title = if text.trim().is_empty() && has_attachments {
                            attachment_title.map_or_else(
                                || t("Image message", "图片消息").into(),
                                |name| derive_title(&name),
                            )
                        } else {
                            derive_title(&references::display(&text))
                        };
                        (title != current_name).then_some(title)
                    } else if let Some(bot_prefix) = current_name
                        .strip_suffix(" · 新话题")
                        .or_else(|| current_name.strip_suffix(" · New topic"))
                    {
                        let topic = if text.trim().is_empty() && has_attachments {
                            attachment_title.map_or_else(
                                || t("Image message", "图片消息").into(),
                                |name| derive_title(&name),
                            )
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
                    && chat.core.phase.accepts_draft()
                    && chat.attachment_import.is_none() =>
            {
                self.choose_chat_attachments(slug, generation, cx);
                return;
            }
            ChatAction::TriggerMention(target)
                if provider_available && target == slug && chat.core.phase.accepts_input() =>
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
                    && let Ok(to) = queues.position(&slug, to_id) =>
            {
                chat.queue_result(queues.move_message(&slug, from_id, to));
                if actively_viewed {
                    chat.mark_error_read();
                }
                cx.notify();
                return;
            }
            ChatAction::Queued(target, generation, id, action)
                if target == slug
                    && generation == chat.generation
                    && let Ok(queues) = &mut self.chats.queues
                    && let Ok(index) = queues.position(&slug, id) =>
            {
                match action {
                    QueuedAction::Steer if provider_available && chat.can_steer(task_agent) => {
                        chat.send_queued(queues, &slug, index, true);
                    }
                    QueuedAction::MoveToFront if index != 0 => {
                        chat.queue_result(queues.move_message(&slug, id, 0));
                    }
                    QueuedAction::Edit
                        if input.read(cx).value().is_empty()
                            && chat.draft_attachments.is_empty()
                            && chat.attachment_import.is_none()
                            && chat.core.phase.accepts_input() =>
                    {
                        if let Some(message) = chat.queue_result(queues.remove(&slug, id)) {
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
                    QueuedAction::MoveToScratchpad => {
                        let eligible =
                            queues
                                .get(&slug)
                                .and_then(|q| q.get(index))
                                .is_some_and(|m| {
                                    !m.notification
                                        && m.attachments.is_empty()
                                        && !m.text.trim().is_empty()
                                });
                        if eligible
                            && let Some(scope) =
                                ScratchNotesData::scope_for_session(&self.view.library, &slug)
                            && let Some(message) = chat.queue_result(queues.remove(&slug, id))
                        {
                            if actively_viewed {
                                chat.mark_error_read();
                            }
                            if self
                                .chats
                                .scratch_notes
                                .data
                                .add(&scope, &message.text, Some(&slug))
                                .is_some()
                            {
                                self.save_scratch_notes();
                                self.push_notice(
                                    notices::NoticeLevel::Info,
                                    t("Moved to scratchpad", "已转为随手记"),
                                    cx,
                                );
                            }
                            self.drive_notifications(w, cx);
                            return;
                        }
                    }
                    QueuedAction::Remove => {
                        chat.queue_result(queues.remove(&slug, id));
                        if actively_viewed {
                            chat.mark_error_read();
                        }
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
                    && chat.core.phase == Phase::Idle
                    && let Ok(queues) = &mut self.chats.queues =>
            {
                chat.send_queued(queues, &slug, 0, false);
            }
            ChatAction::Cancel(target, generation)
                if target == slug
                    && generation == chat.generation
                    && chat.core.phase == Phase::Prompting =>
            {
                chat.send(acp::Input::Cancel);
            }
            ChatAction::Decide(target, generation, token, option)
                if target == slug && generation == chat.generation =>
            {
                if chat.send(acp::Input::Decide(token, option)) {
                    self.drive_notifications(w, cx);
                    if let Some(chat) = self.chats.tasks.get_mut(&target_slug) {
                        chat.sync_transcript();
                    }
                    cx.notify();
                    return;
                }
            }
            ChatAction::Question(target, generation, token, action)
                if target == slug
                    && generation == chat.generation
                    && chat.core.phase == Phase::Prompting =>
            {
                if let Some(card) = chat.current_question_mut(token)
                    && let Some(answer) = card.handle(action, w, cx)
                    && chat.send(acp::Input::Answer(token, answer))
                {
                    chat.question_cards.remove(&token);
                    self.drive_notifications(w, cx);
                    if let Some(chat) = self.chats.tasks.get_mut(&target_slug) {
                        chat.sync_transcript();
                    }
                    cx.notify();
                    return;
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
        if actively_viewed {
            chat.mark_error_read();
        }
        chat.sync_transcript();
        if is_steer_action {
            self.chats.sync_collaboration_rows(&target_slug);
            if task_agent == Agent::AntigravityChat {
                self.sync_antigravity_subagents(&target_slug, cx);
            }
        }
    }

    fn chat_event(
        &mut self,
        slug: &str,
        generation: Uuid,
        delivery: impl Into<Delivery>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.is_session_visible(slug);
        let actively_viewed = self.is_session_actively_viewed(slug, w);
        let Some(chat) = self
            .chats
            .tasks
            .get_mut(slug)
            .filter(|chat| chat.generation == generation)
        else {
            return;
        };
        let delivery = delivery.into();
        let is_previous_delivery = delivery.previous;
        let was_opening = chat.core.phase.is_opening();
        let cancelling = chat.core.phase == Phase::Cancelling;
        let effect = chat.apply_delivery(&delivery);
        let event = match delivery.record {
            Record::Event(event) => event,
            Record::Finished(event, timing) => {
                if let Some(turn) = &mut chat.active_turn {
                    turn.finished = Some(timing);
                }
                event
            }
            _ => return,
        };
        let conversation = self.view.library.sessions().find(|task| task.slug == slug);
        let agent = conversation.map(|task| task.agent);
        let auth_failed = agent == Some(Agent::CodeBuddyChat)
            && matches!(&event, acp::Event::PromptError(error) | acp::Event::Disconnected(error)
                if is_auth_error(error));
        if auth_failed {
            self.settings.reject_codebuddy_token();
        }
        let check_callbacks = matches!(
            event,
            acp::Event::End(_)
                | acp::Event::PromptError(_)
                | acp::Event::Disconnected(_)
                | acp::Event::SteerResult(..)
                | acp::Event::PermissionClosed(_)
                | acp::Event::QuestionClosed(_)
                | acp::Event::Ready(..)
                | acp::Event::ConfigSet(_)
        );
        let refresh_git = matches!(event, acp::Event::End(_))
            && chat.active_turn.is_some()
            && self.view.is_git
            && selected;
        let mut check_subagents = agent == Some(Agent::AntigravityChat)
            && matches!(event, acp::Event::Ready(..) | acp::Event::End(_));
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
            acp::Event::SteeringSupported(supported) => {
                chat.runtime_steering_supported = Some(supported);
                if supported {
                    self.drive_notifications(w, cx);
                }
                cx.notify();
                return;
            }
            acp::Event::HistoryLoaded => {
                if chat.core.phase != Phase::Connecting {
                    return;
                }
                if let Some(staging) = chat.replay_staging.as_deref_mut() {
                    if staging.entries.is_empty() {
                        return;
                    }
                    staging.extract_fork_context_from_history(&self.view.library, slug);
                    chat.core.phase = Phase::LoadingConfig;
                } else {
                    if chat.entries.is_empty() {
                        return;
                    }
                    chat.extract_fork_context_from_history(&self.view.library, slug);
                    chat.core.phase = Phase::LoadingConfig;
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
                        transcript::insert_silent_compact_completions(&mut chat.entries);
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
                let member = self.view.library.group_member(slug);
                let group_member =
                    member.is_some() || task.is_some_and(Conversation::is_group_member);
                let member_override = member.is_some_and(GroupMember::has_config_override);
                let saved_mode = task
                    .filter(|_| !group_member)
                    .and_then(|task| task.permission_mode.as_ref());
                let saved_config = task
                    .map(|task| &task.session_config)
                    .filter(|cfg| !cfg.is_empty());
                if let Some(saved_config) = saved_config {
                    if chat.models.is_none() {
                        chat.fallback_model = saved_config.model.clone();
                    }
                    chat.enqueue_saved_config(saved_config, group_member && saved_mode.is_none());
                } else if (is_brand_new || group_member || member_override)
                    && let Some(agent) = agent
                {
                    chat.enqueue_defaults_for_member(
                        agent,
                        &self.settings.chat_defaults,
                        bot,
                        member,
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
                    chat.core.phase = Phase::Idle;
                    chat.restore_mode(saved_mode);
                    chat.drive_defaults();
                } else {
                    chat.core.phase = Phase::Saving;
                    if self.tx.as_ref().is_none_or(|tx| {
                        tx.send(Command::SaveAcp(slug.to_owned(), session, generation))
                            .is_err()
                    }) {
                        chat.disconnect(
                            t(
                                "Failed to save ACP session: background worker closed",
                                "保存 ACP 会话失败，后台工作线程已关闭",
                            )
                            .into(),
                        );
                    }
                }
            }
            acp::Event::HistoryReply {
                id,
                completed_at,
                elapsed,
            } if chat.core.phase.is_opening() => {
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
            acp::Event::Update(update) if chat.core.phase != Phase::Offline => {
                config_updated = matches!(update.as_ref(), SessionUpdate::ConfigOptionUpdate(_));
                if chat.core.phase.is_opening()
                    && !config_updated
                    && !matches!(update.as_ref(), SessionUpdate::AvailableCommandsUpdate(_))
                    && let Some(staging) = chat.replay_staging.as_deref_mut()
                {
                    staging.update(*update);
                    return;
                }
                let updated_tool_id = (agent == Some(Agent::AntigravityChat))
                    .then(|| match update.as_ref() {
                        SessionUpdate::ToolCall(call) => Some(call.tool_call_id.clone()),
                        SessionUpdate::ToolCallUpdate(update) => Some(update.tool_call_id.clone()),
                        _ => None,
                    })
                    .flatten();
                let now = Instant::now();
                let is_tool = matches!(
                    update.as_ref(),
                    SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_)
                );
                if !is_previous_delivery {
                    chat.record_stream_chunk(&update, now);
                }
                chat.update(*update);
                if !is_previous_delivery && is_tool {
                    chat.sync_tool_stream_state(now);
                }
                if let Some(id) = updated_tool_id {
                    chat.record_background_task_starts();
                    if chat.tools.get(&id).is_some_and(|tool| {
                        tool.is_antigravity_invoke_subagent()
                            || tool.is_antigravity_background_task_related()
                    }) {
                        check_subagents = true;
                    }
                }
                if chat.core.phase.is_opening() {
                    if config_updated {
                        if let Some(agent) = agent {
                            let snapshot = cli::chat_config_json(chat);
                            self.chats.cache_provider_config(agent, snapshot);
                        }
                        cx.notify();
                    }
                    return;
                }
            }
            acp::Event::Update(_) => {}
            acp::Event::Usage(usage) => {
                if chat.core.phase.is_opening()
                    && let Some(staging) = chat.replay_staging.as_deref_mut()
                {
                    staging.usage.merge(usage);
                    return;
                }
                if !is_previous_delivery {
                    chat.settle_stream_usage(&usage, Instant::now());
                }
                chat.usage.merge(usage);
            }
            acp::Event::SteerResult(entry, result) => {
                if result
                    .as_ref()
                    .err()
                    .is_some_and(|e| e.to_ascii_lowercase().contains("already has an active"))
                {
                    chat.runtime_steering_supported = Some(false);
                }
                if let Effect::Steer(msg_id, outcome) = effect {
                    let is_in_flight_notification = msg_id.is_some_and(|id| {
                        self.chats
                            .queues
                            .as_ref()
                            .is_ok_and(|queues| queues.is_in_flight_notification(slug, id))
                    });
                    if is_in_flight_notification && let Some(id) = msg_id {
                        if chat.is_steer_confirmed(entry, &outcome) {
                            let _ = chat.apply_steer_result(entry, outcome);
                            if let Ok(queues) = &mut self.chats.queues {
                                let _ = queues.confirm_notification(slug, id);
                            }
                        } else {
                            chat.core.discard_steer_attempt(id);
                            chat.revert_rejected_notification(entry, id);
                            if let Ok(queues) = &mut self.chats.queues {
                                let _ = queues.reject_notification(slug, id);
                            }
                        }
                    } else if let Some(error) = chat.apply_steer_result(entry, outcome) {
                        chat.set_error(error);
                    }
                }
            }
            acp::Event::ConfigSet(result) => {
                let restoring = chat.core.phase == Phase::RestoringMode;
                let was_default = std::mem::take(&mut chat.applying_default);
                chat.core.phase = Phase::Idle;
                let requested = chat.requested_mode.take();
                match result {
                    Ok(config) => {
                        chat.previous_fallback_model = None;
                        chat.apply_config(config);
                        config_updated = true;
                        if let Some(mode) = requested {
                            if !chat.modes.as_ref().is_some_and(|active| {
                                active.id == mode.id && active.current == mode.value
                            }) {
                                if !was_default {
                                    let message = t(
                                        "Runtime did not confirm the selected permission mode. Please check the current mode.",
                                        "运行时未确认所选权限模式，请检查当前模式。",
                                    )
                                    .to_owned();
                                    chat.set_error(message.clone());
                                    cli_error = Some(message);
                                }
                            } else if !restoring
                                && !conversation.is_some_and(Conversation::is_group_member)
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
                                    chat.core.phase = Phase::SwitchingMode;
                                } else if !was_default {
                                    let message = t(
                                        "Permission mode switched, but could not be saved.",
                                        "权限模式已切换，但无法保存。",
                                    )
                                    .to_owned();
                                    chat.set_error(message.clone());
                                    cli_error = Some(message);
                                }
                            }
                        }
                        if chat.core.phase == Phase::Idle {
                            chat.drive_defaults();
                        }
                    }
                    Err(error) => {
                        if let Some(prev) = chat.previous_fallback_model.take() {
                            chat.fallback_model = prev;
                        }
                        if was_default {
                            chat.drive_defaults();
                        } else {
                            let message = if restoring {
                                tf!(
                                    "Failed to restore previous permission mode. {error}",
                                    "无法恢复上次的权限模式。{error}"
                                )
                            } else {
                                error
                            };
                            chat.set_error(message.clone());
                            cli_error = Some(message);
                        }
                    }
                }
            }
            acp::Event::Permission(token, ref request) => {
                let intercepted = matches!(effect, Effect::Permission)
                    && chat.group_turn.is_some()
                    && request
                        .options
                        .iter()
                        .find(|o| matches!(o.kind, PermissionOptionKind::RejectOnce))
                        .or_else(|| {
                            request
                                .options
                                .iter()
                                .find(|o| matches!(o.kind, PermissionOptionKind::RejectAlways))
                        })
                        .is_some_and(|option| {
                            chat.send(acp::Input::Decide(token, option.option_id.clone()))
                        });
                if !intercepted {
                    if !is_previous_delivery {
                        chat.token_speed.pause_for_human(Instant::now());
                    }
                    if matches!(effect, Effect::Permission) && background {
                        alert_kind = Some(crate::notify::AlertKind::Approval);
                    }
                }
            }
            acp::Event::PermissionClosed(_) => {
                if !is_previous_delivery {
                    chat.sync_tool_stream_state(Instant::now());
                }
            }
            acp::Event::Question(token, _) => {
                if let Effect::Question(question) = effect {
                    if chat.group_turn.is_some() {
                        chat.send(acp::Input::Answer(token, Answer::Decline));
                    } else {
                        if !is_previous_delivery {
                            chat.token_speed.pause_for_human(Instant::now());
                        }
                        chat.question_cards.entry(token).or_insert_with(|| {
                            questions::QuestionCard::new(token, question, w, cx)
                        });
                        if background {
                            alert_kind = Some(crate::notify::AlertKind::Question);
                        }
                    }
                } else {
                    chat.send(acp::Input::Answer(token, Answer::Cancel));
                }
            }
            acp::Event::QuestionClosed(token) => {
                chat.question_cards.remove(&token);
                if !is_previous_delivery {
                    chat.sync_tool_stream_state(Instant::now());
                }
            }
            acp::Event::End(_) if chat.active_turn.is_some() => {
                let Effect::Finished(outcome) = effect else {
                    return;
                };
                let completed = matches!(outcome, ReplyOutcome::Completed);
                let (_, error) = outcome.status();
                let failed = !cancelling && error.is_some();
                let advance_queue = self.chats.queues.as_ref().is_ok_and(|queues| {
                    outcome.should_advance_queue(
                        agent.is_some_and(|agent| self.settings.can_use_provider(agent)),
                        queues.notification_first(slug),
                    )
                });
                chat.helper_finished = completed
                    && conversation.is_some_and(|task| task.helper_for.is_some() && task.side_chat);
                if !advance_queue {
                    chat.send_on_connect = false;
                }
                if completed && !chat.helper_finished && chat.group_turn.is_none() {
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
                let interrupt_label = replies::interrupt_label(&outcome);
                if let Some(error) = error {
                    chat.set_error(error.to_owned());
                }
                if !completed {
                    chat.mark_running_background_tasks_cancelled();
                }
                chat.finish_turn(outcome);
                quota_activity = true;
                save_cache_after = true;
                chat.interrupt_tools(interrupt_label);
                if advance_queue && let Ok(queues) = &mut self.chats.queues {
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
                chat.mark_running_background_tasks_cancelled();
                chat.finish_turn(ReplyOutcome::Failed(error.clone()));
                chat.interrupt_tools(t("Request failed; check results", "请求失败，结果待核对"));
                if auth_failed {
                    chat.release_connection();
                } else {
                    chat.core.phase = Phase::Idle;
                }
                chat.set_error(error);
                save_cache_after = true;
                if had_active_turn && !in_group && background {
                    alert_kind = Some(crate::notify::AlertKind::Failed);
                }
            }
            acp::Event::Disconnected(error) => {
                if chat.active_turn.is_some() && chat.group_turn.is_none() && background {
                    alert_kind = Some(crate::notify::AlertKind::Failed);
                }
                if !was_opening && !chat.showing_cache && !chat.entries.is_empty() {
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
        let ready_to_send = chat.core.phase == Phase::Idle;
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
                chat.disconnected(error, was_opening);
            }
        } else if let Some(message) = cli_error {
            self.chats.fail_cli_job(slug, &message);
        } else {
            self.chats.drive_cli_job(slug);
        }
        self.sync_saved_session_config(slug);
        if let Some(chat) = self.chats.tasks.get_mut(slug) {
            chat.send_on_connect(&mut self.chats.queues, slug);
            if actively_viewed {
                chat.mark_error_read();
            }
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
            self.refresh_git_async(cx);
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
        if let Some((_, _, session)) = self.view.library.session_workspace(&slug)
            && let Some(schedule_id) = session.schedule_id
        {
            self.collapsed_schedules.remove(&schedule_id);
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
                chat.mark_read();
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
            .unwrap_or_else(|| t("Session", "会话"));
        let (level, title, body) = match kind {
            crate::notify::AlertKind::Mention => (
                notices::NoticeLevel::Info,
                t("Mentioned in group chat", "群聊中有人 @ 我"),
                tf!("{session_name} mentioned you", "{session_name} 提到了你"),
            ),
            crate::notify::AlertKind::Approval => (
                notices::NoticeLevel::Warning,
                t("Approval needed", "需要审批"),
                tf!(
                    "{session_name} is waiting for your permission",
                    "{session_name} 正在等待你的权限确认"
                ),
            ),
            crate::notify::AlertKind::Question => (
                notices::NoticeLevel::Warning,
                t("Question pending", "等待回答"),
                tf!(
                    "{session_name} asked a question",
                    "{session_name} 提出了需要回答的问题"
                ),
            ),
            crate::notify::AlertKind::Completed => (
                notices::NoticeLevel::Info,
                t("Reply completed", "回复已完成"),
                tf!(
                    "{session_name} finished replying",
                    "{session_name} 已完成本轮回复"
                ),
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
                    Some(detail) => tf!("{session_name}: {detail}", "{session_name}：{detail}"),
                    None => tf!(
                        "{session_name} reply was interrupted",
                        "{session_name} 本轮回复已中断"
                    ),
                };
                (
                    notices::NoticeLevel::Error,
                    t("Reply interrupted", "回复中断"),
                    body,
                )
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
        transcript_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.render_chat_surface(task, ChatSurface::Main, transcript_width, window, cx)
    }

    pub(super) fn render_chat_surface(
        &self,
        task: &Conversation,
        surface: ChatSurface,
        transcript_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let compact = surface.is_compact();
        let input_entity = self.chat_surface_input(surface);
        let chat = self.chats.tasks.get(&task.slug);
        let queue = self.chats.pending_messages(&task.slug);
        self.mark_connected_read(window, cx);
        let phase = chat.map_or(&Phase::Offline, |chat| &chat.core.phase);
        let connected = self.connection.is_some();
        let busy = self.is_processing() || self.form.is_some() || self.connected_chat_busy(cx);
        let provider_enabled = self.settings.provider_enabled(task.agent);
        let provider_available = connected || self.settings.can_use_provider(task.agent);
        let provider_notice = if provider_enabled {
            t("Managing provider…", "正在管理供应商…")
        } else {
            t("Provider disabled", "供应商已停用")
        };
        let send_ready = *phase == Phase::Idle
            && !busy
            && provider_available
            && self
                .connected_chat()
                .is_none_or(|session| session.read(cx).snapshot.configurable);
        let input_enabled = !busy && provider_available && phase.accepts_input();
        let can_type = !busy && provider_available && phase.accepts_draft();
        let saved = task.acp.as_ref().or_else(|| {
            chat.and_then(|chat| {
                chat.session
                    .as_ref()
                    .filter(|_| chat.restore != Some(acp::Restore::Unavailable))
            })
        });
        let mut transcript = transcript_area(surface).on_mouse_down(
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
            let item_count = chat.transcript.list.item_count();
            let scroll_slug = slug.clone();
            let render_row = cx.processor(move |s, index, window, cx| {
                s.transcript_row_for(
                    &slug,
                    &s.chats.tasks[&slug],
                    index,
                    item_count,
                    surface,
                    transcript_width,
                    window,
                    cx,
                )
                .into_any_element()
            });
            transcript = transcript_list(
                transcript,
                &chat.transcript.list,
                transcript_width,
                render_row,
                move |s| {
                    if let Some(chat) = s.chats.tasks.get_mut(&scroll_slug)
                        && chat.reading == ReadingState::Following
                    {
                        chat.reading = ReadingState::History;
                    }
                },
                cx,
            );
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
        let can_switch_provider = !connected
            && task.can_configure()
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
                transcript =
                    transcript
                        .justify_center()
                        .pb(px(dock_h))
                        .child(connection_indicator(
                            t("Restoring session…", "正在恢复会话…"),
                            false,
                            cx,
                        ));
            } else {
                transcript = transcript
                    .justify_center()
                    .pb(px(dock_h))
                    .child(agent_icon(task.agent, cx).with_size(px(30.)))
                    .child(heading(t("Restore saved session", "恢复已保存的会话")))
                    .child(hint(
                        t(
                            "Restore the saved session from its original working directory.",
                            "从原工作目录恢复已保存的会话。",
                        ),
                        cx,
                    ));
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
                                t("Connecting collaboration session…", "正在连接协作会话…")
                            } else {
                                t(
                                    "No messages yet. Start collaborating below.",
                                    "暂无消息记录，可在下方继续协作",
                                )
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
                        t("Restore session", "恢复原会话")
                    } else {
                        t("Start new chat", "开始新对话")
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
                    t("Refresh workspace", "刷新工作区"),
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
                t("Cancel turn (Esc)", "取消本轮（Esc）")
            } else {
                t("Cancel turn", "取消本轮")
            };
            let (icon, label, tooltip, action, disabled) = if running && !has_payload {
                (
                    gpui::assets::IconName::Pause,
                    t("Cancel turn", "取消本轮"),
                    stop_tooltip.to_owned(),
                    stop.clone(),
                    busy || *phase == Phase::Cancelling,
                )
            } else {
                (
                    gpui::assets::IconName::CornerDownLeft,
                    if enqueue {
                        t("Enqueue", "加入队列")
                    } else {
                        t("Send", "发送消息")
                    },
                    if enqueue && task.draft {
                        t("Saving session", "正在保存会话").into()
                    } else if enqueue {
                        if chat.can_steer(task.agent)
                            && !input_entity.read(cx).value().contains("[skill:")
                            && self.settings.general.send_key == SendKey::Enter
                        {
                            tf!(
                                "Enqueue ({send_key}) · Ctrl+Enter to steer",
                                "加入队列（{send_key}）· Ctrl+Enter 插话"
                            )
                        } else {
                            tf!("Enqueue ({send_key})", "加入队列（{send_key}）")
                        }
                    } else {
                        tf!("Send ({send_key})", "发送消息（{send_key}）")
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
            let stash_btn = self.scratch_stash_button(task, surface, has_text, can_type, cx);
            row()
                .gap_1()
                .when_some(stash_btn, |d, btn| d.child(btn))
                .when(running && has_payload, |d| {
                    d.child(
                        Button::new(surface.id("chat-stop"))
                            .ghost()
                            .icon(gpui::assets::IconName::Pause)
                            .size(px(32.))
                            .rounded(px(8.))
                            .accessibility_label(t("Cancel turn", "取消本轮"))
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
        let floor_tokens_per_sec = chat.map_or(0.0, |c| c.floor_tokens_per_sec(Instant::now()));
        let (floor_energy, floor_pace) =
            ambient_floor::floor_drive(phase.is_running(), floor_tokens_per_sec);
        let floor_animate =
            !self.hidden_to_tray && !cx.reduce_motion() && window.is_window_active();
        let composer_ring = cx.theme().ring;
        let composer_dark = cx.theme().is_dark();
        let composer_radius = px(18.);
        let composer = composer_frame(surface, &surfaces, composer_focus, cx)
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
                                        let tip = tf!(
                                            "Forked from \"{}\" · First message will include the prior {} messages as context",
                                            "已从「{}」分叉 · 首条消息将自动附带前 {} 条历史上下文",
                                            fork.origin_name,
                                            fork.message_count
                                        );
                                        move |w, cx| Tooltip::new(tip.clone()).build(w, cx)
                                    })
                                    .child(tf!(
                                        "Forked from \"{}\" · First message will include the prior {} messages as context",
                                        "已从「{}」分叉 · 首条消息将自动附带前 {} 条历史上下文",
                                        fork.origin_name,
                                        fork.message_count
                                    )),
                            )
                            .child(
                                Button::new(surface.id("clear-fork-seed"))
                                    .ghost()
                                    .xsmall()
                                    .size(px(20.))
                                    .rounded(px(5.))
                                    .icon(IconName::Close)
                                    .tooltip(t(
                                        "Remove fork context (send as a brand new session)",
                                        "移除分叉上下文（作为全新会话发送）",
                                    ))
                                    .accessibility_label(t("Remove fork context", "移除分叉上下文"))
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
                            .aria_label(t("Pending attachments", "待发附件"))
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
                    d.child(hint(t("Adding attachments…", "正在添加附件…"), cx))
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
                                .aria_label(if compact {
                                    t("Collaboration message", "协作消息")
                                } else {
                                    t("Chat message", "聊天消息")
                                })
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
                    .items_center()
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .min_h(px(34.))
                            .items_center()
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
                                        .accessibility_label(t("Add attachments", "添加附件"))
                                        .tooltip(t(
                                            "Add attachments · Multi-select, drag & drop, or Ctrl+V",
                                            "添加附件 · 支持多选、拖入、Ctrl+V",
                                        ))
                                        .disabled(!can_type || chat.attachment_import.is_some())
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
                                        .accessibility_label(t(
                                            "Reference workspace data",
                                            "引用工作台数据",
                                        ))
                                        .tooltip(t(
                                            "Reference sessions, models, files, etc. (@)",
                                            "引用会话、模型、文件等（@）",
                                        ))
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
                                .child(self.scratch_toolbar_button(task, surface, busy, cx))
                                .child(div().w(px(1.)).h(px(16.)).mx_1().bg(surfaces.line))
                            })
                            .when(!connected, |d| d.child(self.session_extension_button(&task.slug, cx)))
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
                                chat.is_some_and(|c| c.showing_cache && c.core.phase.is_opening()),
                                |d| {
                                    d.child(
                                        row()
                                            .pl_1()
                                            .gap_1p5()
                                            .items_center()
                                            .child(loading_bars(cx.theme().ring, 0.45))
                                            .child(
                                                hint(
                                                    t("Restoring in background…", "后台恢复中…"),
                                                    cx,
                                                )
                                                .text_xs(),
                                            ),
                                    )
                                },
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .min_h(px(34.))
                            .items_center()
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
                    floor_pace,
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
        let show_bot_capsule = !connected
            && task.can_configure()
            && empty_entries
            && !self.view.library.global_bots.is_empty();
        let hero_h = 136.0_f32
            + if active_bot_present { 26.0 } else { 0.0 }
            + if show_bot_capsule { 46.0 } else { 0.0 };
        let show_hero = landing || exiting_landing;
        let composer_box = div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .occlude()
            .child(composer)
            .child(effects::frost_grain(
                surface.id("chat-composer-frost"),
                composer_radius,
                composer_dark,
                window,
                cx,
            ))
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
                if !connected && is_auth_error(error) {
                    let agent = task.agent;
                    let (logging_in, busy) = self.settings.provider_login_state(agent);
                    let wait_hint = if agent.uses_browser_login() {
                        t(
                            "Waiting for login… Complete authentication in the opened browser.",
                            "正在等待登录完成，请在打开的浏览器中完成认证…",
                        )
                    } else if matches!(agent, Agent::CodeBuddyChat | Agent::PiChat) {
                        t(
                            "Run /login in the opened terminal to authenticate. The terminal will close and refresh automatically once signed in…",
                            "请在弹出的终端中输入 /login 完成认证，登录成功后将自动关闭终端并刷新状态…",
                        )
                    } else {
                        t(
                            "Waiting for login… Complete authentication in the opened terminal. Status will refresh automatically…",
                            "正在等待登录完成，请在弹出的终端中完成认证，完成后将自动刷新状态…",
                        )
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
                                            t("Signing in…", "登录中…")
                                        } else {
                                            t("Sign in", "立即登录")
                                        })
                                        .accessibility_label(tf!(
                                            "Sign in to {}",
                                            "立即登录 {}",
                                            agent.name()
                                        ))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.open_provider_login(agent, w, cx);
                                        })),
                                )
                                .child(
                                    Button::new(surface.id("chat-auth-settings"))
                                        .small()
                                        .ghost()
                                        .rounded(px(8.))
                                        .label(t("Provider settings", "供应商设置"))
                                        .accessibility_label(t(
                                            "Open provider settings",
                                            "打开供应商设置",
                                        ))
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.open_providers_settings(w, cx);
                                        })),
                                ),
                        );
                    d.child(chat_column_for(surface).py_2().child(banner))
                } else {
                    d.child(
                        chat_column_for(surface).py_2().child(
                            div()
                                .w_full()
                                .occlude()
                                .child(error_message("acp-error", error, cx)),
                        ),
                    )
                }
            })
            .when_some(
                chat.and_then(|chat| chat.queue_error.as_ref()),
                |d, error| {
                    d.child(
                        chat_column_for(surface).py_2().child(
                            div()
                                .w_full()
                                .occlude()
                                .child(error_message("queue-error", error, cx)),
                        ),
                    )
                },
            )
            .when_some(
                chat.and_then(|chat| chat.timing_error.as_ref()),
                |d, error| {
                    d.child(chat_column_for(surface).py_2().child(
                        div().w_full().occlude().child(error_message(
                            "reply-timing-error",
                            error,
                            cx,
                        )),
                    ))
                },
            )
            .child(
                self.composer_panels(task, chat, surface, cx)
                    .when_some(
                        chat.and_then(|chat| {
                            self.background_tasks_card(&task.slug, surface, chat, cx)
                        }),
                        |d, card| d.child(div().w_full().flex_shrink_0().occlude().child(card)),
                    )
                    .when_some(chat.zip(queue), |d, (chat, queue)| {
                        d.child(
                            div()
                                .w_full()
                                .flex_shrink_0()
                                .occlude()
                                .child(self.message_queue(
                                    &task.slug,
                                    surface,
                                    chat,
                                    queue,
                                    busy,
                                    provider_available,
                                    window,
                                    cx,
                                )),
                        )
                    })
                    .when_some(
                        self.scratch_notes_card(
                            task,
                            surface,
                            chat,
                            queue.is_some(),
                            landing,
                            can_type && *phase != Phase::Offline,
                            window,
                            cx,
                        ),
                        |d, card| d.child(div().w_full().flex_shrink_0().occlude().child(card)),
                    )
                    .child(composer_box),
            );
        let measured_steady_dock = div()
            .w_full()
            .on_children_prepainted(cx.processor(move |s, bounds: Vec<Bounds<Pixels>>, w, cx| {
                if landing {
                    return;
                }
                if let Some(first) = bounds.first() {
                    let h = f32::from(first.size.height);
                    let max_dock = (f32::from(w.viewport_size().height) - 140.).clamp(240., 760.);
                    if h > 20.0 && s.chats.set_dock_height(surface, h, max_dock) {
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
                                tf!(
                                    "Stop using Bot \"{}\"",
                                    "取消使用 Bot「{}」",
                                    bot.name
                                )
                            } else if in_project {
                                tf!(
                                    "Chat as Bot \"{}\" in this project ({} · includes project & personal memory)",
                                    "在当前项目中以 Bot「{}」身份对话（{} · 携带项目记忆与专属记忆）",
                                    bot.name,
                                    bot.agent.name()
                                )
                            } else {
                                tf!(
                                    "Chat as Bot \"{}\" ({})",
                                    "以 Bot「{}」身份对话（{}）",
                                    bot.name,
                                    bot.agent.name()
                                )
                            };
                            let action = Click::AssignSessionBot(task.slug.clone(), next);
                            let assign = cx.listener(move |s, _: &ClickEvent, window, cx| {
                                s.click(action.clone(), window, cx);
                            });
                            segmented_toggle(("chat-hero-bot", i), selected, &surfaces, cx)
                                .accessibility_label(bot.name.clone())
                                .disabled(!can_configure || !self.settings.can_use_provider(bot.agent))
                                .child(crate::ui::bots::bot_pixel_avatar(
                                    bot.resolved_avatar(),
                                    px(14.),
                                    px(4.),
                                ))
                                .child(bot.name.clone())
                                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                .on_change(move |_, event, window, cx| assign(event, window, cx))
                        });
                    row()
                        .gap_2()
                        .flex_wrap()
                        .justify_center()
                        .items_center()
                        .child(hint(t("As Bot", "以 Bot 身份"), cx).text_xs())
                        .child(segmented_toggles("chat-hero-bots", &surfaces).flex_wrap().justify_center().children(pills))
                });
                let hero_icon = if let Some(bot) = active_bot {
                    crate::ui::bots::bot_pixel_avatar(bot.resolved_avatar(), px(38.), px(12.))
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
                    Some(bot) => tf!("Chat with {}", "与 {} 对话", bot.name),
                    None => t("How can I help?", "有什么可以帮你？").to_owned(),
                };
                let hero_subtitle = active_bot.map(|_| {
                    if in_project {
                        t(
                            "Persona, personal memory, and project memory enabled",
                            "已启用角色设定、专属记忆与当前项目记忆",
                        )
                    } else {
                        t(
                            "Persona and personal memory enabled",
                            "已启用角色设定与专属记忆",
                        )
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
        chat_surface()
            .when(!compact, |d| {
                d.when_some(self.view.library.member_group(&task.slug), |d, group| {
                    d.child(
                        row().px_3().py_1().child(
                            self.button(
                                "return-to-group",
                                tf!("Back to group · {}", "返回群聊 · {}", group.name),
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
                        .children(self.connected_chat().cloned())
                })
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    // Ambient optical horizon mist glows along the bottom
                    // behind both the clipped transcript and floating composer
                    // without introducing any double-composited veil over the
                    // translucent pane surface.
                    .children(floor_element)
                    .child(transcript_viewport(
                        transcript,
                        visible_chat,
                        task,
                        surface,
                        dock_h,
                        cx,
                    ))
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
        if chat.core.permissions().is_empty() {
            let card = chat
                .core
                .questions()
                .front()
                .and_then(|(token, _)| chat.question_cards.get(token));
            return column.when_some(card, |d, card| {
                let slug = task.slug.clone();
                let generation = chat.generation;
                let token = card.token;
                d.pt_4().child(
                    div()
                        .w_full()
                        .min_h_0()
                        .occlude()
                        .debug_selector(|| "question-panel-slot".into())
                        .child(card.panel(
                            chat.core.questions().len(),
                            self.is_processing() || self.connected_chat_busy(cx),
                            &Surfaces::for_mode(self.settings.appearance.frosted_glass, cx),
                            cx,
                            move |s, action, w, cx| {
                                s.chat_action(
                                    ChatAction::Question(slug.clone(), generation, token, action),
                                    w,
                                    cx,
                                );
                            },
                        )),
                )
            });
        }
        let column = column.pt_4();
        let approvals = col()
            .id(SharedString::from(format!("approvals-{}", task.slug)))
            .role(Role::Group)
            .aria_label(t("Session approvals", "会话审批"))
            .min_h_0()
            .max_h(px(APPROVAL_MAX_HEIGHT))
            .occlude();
        if let [permission] = chat.core.permissions() {
            return column.child(approvals.child(self.permission(0, permission, chat, task, cx)));
        }
        let cards = chat
            .core
            .permissions()
            .iter()
            .enumerate()
            .map(|(i, permission)| {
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
        let phase = chat.map_or(&Phase::Offline, |chat| &chat.core.phase);
        let is_connecting = switching_provider_target.is_some()
            || matches!(phase, Phase::Connecting | Phase::LoadingConfig);
        let is_switching_model =
            matches!(phase, Phase::SwitchingModel) || chat.is_some_and(|c| c.applying_default);
        let runtime_models = (!is_connecting)
            .then(|| chat.and_then(|chat| chat.models.as_ref()))
            .flatten();
        let fallback_models =
            if self.connection.is_none() && !is_connecting && runtime_models.is_none() {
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
        let thoughts = (!is_connecting)
            .then(|| {
                chat.and_then(|c| c.thoughts.as_ref())
                    .filter(|t| !t.choices.is_empty())
            })
            .flatten();
        let thought_name = thoughts.map(|t| t.current_name()).filter(|n| !n.is_empty());
        let speeds = (!is_connecting)
            .then(|| {
                chat.and_then(|c| c.speeds.as_ref())
                    .filter(|s| s.choices.len() > 1)
            })
            .flatten();
        let speed_name = speeds.map(|s| s.current_name()).filter(|n| !n.is_empty());
        let fast_on = speeds.is_some_and(|s| s.current.0.as_ref() != "default");
        let has_popover_options =
            models.is_some_and(|m| !m.choices.is_empty()) || thoughts.is_some() || speeds.is_some();
        let trigger_state = model_selector_trigger_state(
            display_agent,
            phase,
            chat.is_some_and(|c| c.showing_cache),
            switching_provider_target.is_some(),
            is_switching_model,
            name,
            can_switch_provider,
            enabled && has_popover_options,
        );
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let mut detail_parts = vec![display_agent.name().to_owned(), trigger_state.label.clone()];
        if let Some(thought) = thought_name {
            detail_parts.push(tf!("Thinking: {thought}", "思考：{thought}"));
        }
        if let Some(speed) = speed_name {
            detail_parts.push(tf!("Speed: {speed}", "速度：{speed}"));
        }
        let detail_summary = detail_parts.join(" · ");
        let tooltip = if can_switch_provider {
            if thoughts.is_some() || speeds.is_some() {
                tf!(
                    "{detail_summary} (Click to switch provider, model, or reasoning)",
                    "{detail_summary}（点击切换供应商、模型或推理设置）"
                )
            } else {
                tf!(
                    "{detail_summary} (Click to switch provider or model)",
                    "{detail_summary}（点击切换供应商或模型）"
                )
            }
        } else if thoughts.is_some() || speeds.is_some() {
            tf!(
                "{detail_summary} (Click to adjust model or reasoning)",
                "{detail_summary}（点击切换模型或推理设置）"
            )
        } else {
            detail_summary.clone()
        };
        let disabled = !trigger_state.can_open;
        let trigger_icon = agent_icon(display_agent, cx)
            .with_size(px(15.))
            .flex_shrink_0()
            .when(disabled, |icon| icon.opacity(0.45));
        let trigger = Button::new(SharedString::from(format!("chat-model-{}", task.slug)))
            .debug_selector(|| "chat-model-trigger".into())
            .small()
            .ghost()
            .child(
                row()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(trigger_icon)
                    .child(
                        row()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .child(
                                div()
                                    .max_w(px(if compact { 84. } else { 184. }))
                                    .truncate()
                                    .child(trigger_state.label.clone()),
                            )
                            .when_some(thought_name, |r, thought| {
                                r.child(
                                    div()
                                        .flex_shrink_0()
                                        .when(!disabled, |d| d.text_color(surfaces.sub))
                                        .child("·"),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .when(!disabled, |d| d.text_color(surfaces.soft))
                                        .child(thought.to_owned()),
                                )
                            })
                            .when(fast_on, |r| {
                                r.child(
                                    Icon::new(gpui::assets::IconName::Zap)
                                        .with_size(px(12.))
                                        .flex_shrink_0()
                                        .when(!disabled, |icon| icon.text_color(cx.theme().ring)),
                                )
                            })
                            .when(trigger_state.loading, |r| {
                                r.child(Spinner::new().xsmall().color(cx.theme().ring))
                            }),
                    )
                    .child(
                        Icon::new(gpui::assets::IconName::ChevronDown)
                            .with_size(px(12.))
                            .flex_shrink_0()
                            .when(!disabled, |icon| icon.text_color(surfaces.sub)),
                    ),
            )
            .accessibility_label(tf!(
                "Select model · {detail_summary}",
                "选择模型 · {detail_summary}"
            ))
            .tooltip(tooltip);

        if disabled {
            return trigger.disabled(true).into_any_element();
        }

        let slug = task.slug.clone();
        let slug_open = task.slug.clone();
        let default_open = self.chats.model_popover_open.as_deref() == Some(task.slug.as_str());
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
        .w(px(if compact { 296. } else { 380. }))
        .bg(popover_bg)
        .rounded(px(14.))
        .border_1()
        .border_color(line)
        .shadow(shadow)
        .trigger(trigger)
        .on_open_change(move |open, window, cx| {
            let open = *open;
            let slug_open = slug_open.clone();
            let mut input_to_clear = None;
            let _ = weak_open.update(cx, |s, cx| {
                if open {
                    s.chats.model_popover_open = Some(slug_open);
                } else {
                    if s.chats.model_popover_open.as_deref() == Some(slug_open.as_str()) {
                        s.chats.model_popover_open = None;
                        *s.chats.model_popover_view.borrow_mut() = None;
                    }
                    if !s.chats.model_search_input.read(cx).value().is_empty() {
                        input_to_clear = Some(s.chats.model_search_input.clone());
                    }
                }
            });
            if let Some(input) = input_to_clear {
                input.update(cx, |i, cx| i.set_value("", window, cx));
            }
        })
        .content(move |_, window, cx| {
            let popover = cx.weak_entity();
            let Some(workspace) = weak_content.upgrade() else {
                return div().into_any_element();
            };
            let max_body_h = (f32::from(window.viewport_size().height) - 220.).clamp(160., 300.);
            let ws = workspace.read(cx);
            *ws.chats.model_popover_view.borrow_mut() = Some(popover.clone());
            ws.render_model_popover(&slug, weak_content.clone(), popover, max_body_h, cx)
                .into_any_element()
        })
        .into_any_element()
    }

    fn select_first_filtered_model_in_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slug) = self.chats.model_popover_open.clone() else {
            return;
        };
        let Some((_, _, task)) = self.view.library.session_workspace(&slug) else {
            return;
        };
        let switching_provider_target = match self.pending_command.as_ref() {
            Some(PendingCommand::ConfigureSession(target_slug, target)) if target_slug == &slug => {
                Some(*target)
            }
            _ => None,
        };
        let display_agent = switching_provider_target.unwrap_or(task.agent);
        let chat = self.chats.tasks.get(&slug);
        let phase = chat.map_or(&Phase::Offline, |c| &c.core.phase);
        let is_connecting = switching_provider_target.is_some()
            || matches!(phase, Phase::Connecting | Phase::LoadingConfig);
        let is_switching_model =
            matches!(phase, Phase::SwitchingModel) || chat.is_some_and(|c| c.applying_default);
        let provider_available =
            self.connection.is_some() || self.settings.can_use_provider(display_agent);
        let can_select_model = *phase == Phase::Idle
            && !self.connected_chat_busy(cx)
            && !self.is_processing()
            && self.form.is_none()
            && provider_available
            && !is_switching_model;
        if !can_select_model || is_connecting {
            return;
        }
        let query = self.chats.model_search_input.read(cx).value().to_string();
        let runtime_models = chat.and_then(|c| c.models.as_ref());
        let fallback_models = if self.connection.is_none() && runtime_models.is_none() {
            chat.and_then(|c| {
                fallback_model_config_for(
                    &self.view.library,
                    &self.settings.chat_defaults,
                    &self.ui_state.known_models,
                    &self.chats.provider_configs,
                    task,
                    c,
                )
            })
        } else {
            None
        };
        let Some((chat, models)) = chat.zip(runtime_models.or(fallback_models.as_ref())) else {
            return;
        };
        let Some(choice) = models
            .choices
            .iter()
            .find(|c| model_matches_query(&c.name, c.value.0.as_ref(), &query))
        else {
            return;
        };
        let generation = chat.generation;
        let model_id = models.id.clone();
        let selected = choice.value == models.current;
        let next_val = choice.value.clone();
        if !selected {
            let action = ChatAction::SetConfig(slug, generation, model_id, next_val);
            self.click(Click::Chat(action), window, cx);
        }
        if !query.is_empty() {
            self.chats
                .model_search_input
                .update(cx, |i, cx| i.set_value("", window, cx));
        }
    }

    fn render_model_search_bar(
        &self,
        query: &str,
        matched: usize,
        total: usize,
        surfaces: &Surfaces,
        cx: &App,
    ) -> Div {
        let has_query = !query.trim().is_empty();
        row()
            .debug_selector(|| "model-popover-search".into())
            .w_full()
            .h(px(32.))
            .px_2p5()
            .gap_1p5()
            .items_center()
            .rounded(px(8.))
            .bg(surfaces.inset)
            .border_1()
            .border_color(if has_query {
                surfaces.accent_edge
            } else {
                surfaces.line
            })
            .child(
                Icon::new(gpui::assets::IconName::Search)
                    .with_size(px(13.5))
                    .text_color(if has_query {
                        cx.theme().ring
                    } else {
                        surfaces.sub
                    })
                    .flex_shrink_0(),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.chats.model_search_input)
                        .appearance(false)
                        .cleanable(true)
                        .h(px(28.))
                        .aria_label(t("Search models", "搜索模型")),
                ),
            )
            .when(has_query, |r| {
                r.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_family(mono_font(cx))
                        .text_color(if matched == 0 {
                            surfaces.negative
                        } else {
                            surfaces.soft
                        })
                        .child(format!("{matched}/{total}")),
                )
            })
    }

    pub(super) fn available_models_for_agent(
        &self,
        agent: Agent,
    ) -> Vec<state_store::CachedModelChoice> {
        let cached = self
            .ui_state
            .known_models
            .get(settings::provider_config_key(agent));
        for session in self
            .view
            .library
            .sessions()
            .filter(|s| !s.archived && s.agent == agent)
        {
            if let Some(chat) = self.chats.tasks.get(&session.slug)
                && let Some(models) = chat.models.as_ref()
                && !models.choices.is_empty()
            {
                let live_current = models.current.0.as_ref();
                let live_has_speed = chat.speeds.is_some();
                return models
                    .choices
                    .iter()
                    .map(|choice| {
                        let value = choice.value.0.to_string();
                        let supports_fast = cached
                            .and_then(|list| {
                                list.iter()
                                    .find(|m| m.value.eq_ignore_ascii_case(&value))
                                    .and_then(|m| m.supports_fast)
                            })
                            .or_else(|| {
                                (value.eq_ignore_ascii_case(live_current)).then_some(live_has_speed)
                            });
                        state_store::CachedModelChoice {
                            value,
                            name: choice.name.clone(),
                            supports_fast,
                        }
                    })
                    .collect();
            }
        }
        cached.cloned().unwrap_or_default()
    }

    fn render_model_search_empty(&self, query: &str, surfaces: &Surfaces) -> Div {
        let search_input = self.chats.model_search_input.clone();
        col()
            .debug_selector(|| "model-popover-search-empty".into())
            .w_full()
            .py_5()
            .px_3()
            .gap_2()
            .items_center()
            .child(
                div()
                    .text_xs()
                    .text_color(surfaces.soft)
                    .text_center()
                    .child(tf!(
                        "No models matching \"{}\"",
                        "未找到匹配「{}」的模型",
                        query.trim()
                    )),
            )
            .child(
                Button::new("model-popover-clear-search")
                    .ghost()
                    .xsmall()
                    .rounded(px(7.))
                    .label(t("Clear search", "清除搜索"))
                    .on_click(move |_, w, cx| {
                        search_input.update(cx, |input, cx| {
                            input.set_value("", w, cx);
                            input.focus(w, cx);
                        });
                    }),
            )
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
            return col()
                .p_3()
                .child(hint(t("Session unavailable", "会话不可用"), cx).text_xs());
        };
        let chat = self.chats.tasks.get(slug);
        let phase = chat.map_or(&Phase::Offline, |chat| &chat.core.phase);
        let switching_provider_target = match self.pending_command.as_ref() {
            Some(PendingCommand::ConfigureSession(target_slug, target)) if target_slug == slug => {
                Some(*target)
            }
            _ => None,
        };
        let display_agent = switching_provider_target.unwrap_or(task.agent);
        let empty_entries = chat.is_none_or(|chat| chat.transcript.list.item_count() == 0);
        let queue = self.chats.pending_messages(slug);
        let saved = task.acp.as_ref().or_else(|| {
            chat.and_then(|chat| {
                chat.session
                    .as_ref()
                    .filter(|_| chat.restore != Some(acp::Restore::Unavailable))
            })
        });
        let can_switch_provider = self.connection.is_none()
            && task.can_configure()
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
        let provider_available =
            self.connection.is_some() || self.settings.can_use_provider(display_agent);

        let runtime_models = (!is_connecting)
            .then(|| chat.and_then(|chat| chat.models.as_ref()))
            .flatten();
        let fallback_models =
            if self.connection.is_none() && !is_connecting && runtime_models.is_none() {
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
            && !self.connected_chat_busy(cx)
            && !self.is_processing()
            && self.form.is_none()
            && provider_available
            && !is_switching_model;

        let thoughts = (!is_connecting)
            .then(|| {
                chat.and_then(|c| c.thoughts.as_ref())
                    .filter(|t| !t.choices.is_empty())
            })
            .flatten();
        let speeds = (!is_connecting)
            .then(|| {
                chat.and_then(|c| c.speeds.as_ref())
                    .filter(|s| s.choices.len() > 1)
            })
            .flatten();
        let footer_reserve = match (thoughts.is_some(), speeds.is_some()) {
            (true, true) => 112.,
            (true, false) => 68.,
            (false, true) => 46.,
            (false, false) => 0.,
        };
        let list_max_h = (max_body_h - 40. - footer_reserve).max(112.);

        let query = self.chats.model_search_input.read(cx).value().to_string();
        let slug_owned = slug.to_owned();
        let activity_badge: Option<AnyElement> = if is_connecting {
            Some(
                row()
                    .gap_1p5()
                    .items_center()
                    .flex_shrink_0()
                    .child(Spinner::new().xsmall().color(cx.theme().ring))
                    .child(div().text_xs().text_color(cx.theme().ring).child(
                        if switching_provider_target.is_some() {
                            t("Switching…", "切换中…")
                        } else {
                            t("Connecting…", "连接中…")
                        },
                    ))
                    .into_any_element(),
            )
        } else if is_switching_model {
            Some(
                row()
                    .gap_1p5()
                    .items_center()
                    .flex_shrink_0()
                    .child(Spinner::new().xsmall().color(cx.theme().ring))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().ring)
                            .child(t("Switching…", "切换中…")),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let header = if can_switch_provider {
            let status_badge: Option<AnyElement> = activity_badge.or_else(|| {
                if chat.and_then(|c| c.error.as_ref()).is_some() {
                    Some(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(surfaces.negative)
                            .child(t("Connection error", "连接异常"))
                            .into_any_element(),
                    )
                } else {
                    models.map(|m| {
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(surfaces.soft)
                            .child(tf!("{} models", "{} 个模型", m.choices.len()))
                            .into_any_element()
                    })
                }
            });

            let provider_tabs = Agent::ALL
                .into_iter()
                .enumerate()
                .filter(|(_, agent)| self.settings.provider_enabled(*agent))
                .map(|(i, agent)| {
                    let selected = display_agent == agent;
                    let available = self.settings.can_use_provider(agent);
                    let clickable = available && !selected && self.pending_command.is_none();
                    let weak_click = weak.clone();
                    let slug_click = slug_owned.clone();
                    let tip = if !available {
                        tf!(
                            "{} · Managing provider, switching unavailable",
                            "{} · 正在管理中，暂不可切换",
                            agent.name()
                        )
                    } else {
                        agent.name().to_owned()
                    };
                    let mut icon = agent_icon(agent, cx).with_size(px(15.));
                    if selected {
                        icon = icon.text_color(surfaces.tab_active_agent);
                    } else {
                        icon = icon.opacity(0.8);
                    }
                    div()
                        .id(("model-popover-provider", i))
                        .debug_selector(move || format!("model-popover-provider-{i}"))
                        .role(Role::Tab)
                        .aria_label(agent.name())
                        .w(px(32.))
                        .h(px(26.))
                        .rounded(px(7.))
                        .border_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(selected, |d| {
                            d.bg(surfaces.tab_active_bg)
                                .border_color(surfaces.tab_active_border)
                                .text_color(surfaces.tab_active_fg)
                        })
                        .when(!selected, |d| {
                            d.border_color(transparent_black())
                                .text_color(surfaces.tab_inactive_fg)
                                .when(clickable, |d| {
                                    d.cursor_pointer().hover(|s| {
                                        s.bg(surfaces.tint).text_color(cx.theme().foreground)
                                    })
                                })
                        })
                        .when(!available, |d| d.opacity(0.45))
                        .child(icon)
                        .tooltip(move |w, cx| {
                            let label = tip.clone();
                            Tooltip::element(move |_, _| {
                                div()
                                    .debug_selector(|| "model-provider-tab-tooltip".into())
                                    .text_sm()
                                    .child(label.clone())
                            })
                            .build(w, cx)
                        })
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

            row()
                .w_full()
                .px_2p5()
                .py_2()
                .justify_between()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(surfaces.line)
                .child(
                    row()
                        .id("model-popover-provider-tabs")
                        .role(Role::TabList)
                        .items_center()
                        .p(px(3.))
                        .gap_1()
                        .rounded(px(10.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .children(provider_tabs),
                )
                .children(status_badge)
        } else {
            let bound_name = display_agent.name().to_owned();
            row()
                .w_full()
                .px_2p5()
                .py_2()
                .justify_between()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(surfaces.line)
                .child(
                    row()
                        .items_center()
                        .p(px(3.))
                        .rounded(px(10.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(
                            div()
                                .id("model-popover-bound-provider")
                                .debug_selector(|| "model-popover-bound-provider".into())
                                .role(Role::Tab)
                                .aria_label(bound_name.clone())
                                .w(px(32.))
                                .h(px(26.))
                                .rounded(px(7.))
                                .border_1()
                                .bg(surfaces.tab_active_bg)
                                .border_color(surfaces.tab_active_border)
                                .text_color(surfaces.tab_active_fg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    agent_icon(display_agent, cx)
                                        .with_size(px(15.))
                                        .text_color(surfaces.tab_active_agent),
                                )
                                .tooltip(move |w, cx| {
                                    let label = bound_name.clone();
                                    Tooltip::element(move |_, _| {
                                        div()
                                            .debug_selector(|| "model-provider-tab-tooltip".into())
                                            .text_sm()
                                            .child(label.clone())
                                    })
                                    .build(w, cx)
                                }),
                        ),
                )
                .child(activity_badge.unwrap_or_else(|| {
                    div()
                        .text_xs()
                        .text_color(surfaces.soft)
                        .child(t("Provider bound to session", "会话已绑定供应商"))
                        .into_any_element()
                }))
        };

        let body = if is_connecting {
            let cached_preview = self
                .ui_state
                .known_models
                .get(settings::provider_config_key(display_agent))
                .filter(|list| !list.is_empty());
            let default_for_agent = self.settings.chat_defaults.default_model(display_agent);

            let preview = if let Some(cached) = cached_preview {
                let total_count = cached.len();
                let filtered: Vec<_> = cached
                    .iter()
                    .enumerate()
                    .filter(|(_, choice)| model_matches_query(&choice.name, &choice.value, &query))
                    .collect();
                let matched_count = filtered.len();
                let list_el = if filtered.is_empty() {
                    self.render_model_search_empty(&query, &surfaces)
                        .into_any_element()
                } else {
                    let rows = filtered.into_iter().map(|(idx, choice)| {
                        let is_default = default_for_agent
                            .is_some_and(|v| v.eq_ignore_ascii_case(&choice.value));
                        let tip_name = choice.name.clone();
                        let tip_value = choice.value.clone();
                        row()
                            .id(("model-popover-preview", idx))
                            .w_full()
                            .min_h(px(30.))
                            .px_2p5()
                            .py_1()
                            .rounded(px(8.))
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .tooltip(move |w, cx| {
                                build_model_choice_tooltip(&tip_name, &tip_value, w, cx)
                            })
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
                                        .child(t("Default", "默认")),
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
                    .max_h(px(list_max_h))
                    .into_any_element()
                };
                col()
                    .w_full()
                    .gap_1p5()
                    .child(self.render_model_search_bar(
                        &query,
                        matched_count,
                        total_count,
                        &surfaces,
                        cx,
                    ))
                    .child(list_el)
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
                            .child(Skeleton::new().w(relative(ratio)).h(px(12.)).rounded_md())
                    }))
                    .into_any_element()
            };

            col().w_full().p_2().gap_1p5().child(preview)
        } else if let Some((chat, models)) = chat.zip(models).filter(|(_, m)| !m.choices.is_empty())
        {
            let generation = chat.generation;
            let model_id = models.id.clone();
            let current = models.current.clone();
            let total_count = models.choices.len();
            let filtered: Vec<_> = models
                .choices
                .iter()
                .enumerate()
                .filter(|(_, choice)| {
                    model_matches_query(&choice.name, choice.value.0.as_ref(), &query)
                })
                .collect();
            let matched_count = filtered.len();
            let list_el = if filtered.is_empty() {
                self.render_model_search_empty(&query, &surfaces)
                    .into_any_element()
            } else {
                let rows = filtered.into_iter().map(|(idx, choice)| {
                    let selected = choice.value == current;
                    let value = choice.value.clone();
                    let name = choice.name.clone();
                    let tip_name = name.clone();
                    let tip_value = choice.value.0.to_string();
                    let weak_click = weak.clone();
                    let slug_click = slug_owned.clone();
                    let model_id_click = model_id.clone();
                    div()
                        .id(("model-popover-choice", idx))
                        .debug_selector(move || format!("model-popover-choice-{idx}"))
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
                        .tooltip(move |w, cx| {
                            build_model_choice_tooltip(&tip_name, &tip_value, w, cx)
                        })
                        .when(can_select_model, |d| {
                            d.cursor_pointer().hover(|s| s.bg(surfaces.tint)).on_click(
                                move |_, w, cx| {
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
                                },
                            )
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
                scroll_edges::VerticalScroll::new(
                    col()
                        .id("model-popover-choices")
                        .w_full()
                        .gap_0p5()
                        .children(rows),
                )
                .max_h(px(list_max_h))
                .into_any_element()
            };
            col()
                .w_full()
                .p_2()
                .gap_1p5()
                .child(self.render_model_search_bar(
                    &query,
                    matched_count,
                    total_count,
                    &surfaces,
                    cx,
                ))
                .child(list_el)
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
                                    .label(t("Retry connection", "重试连接"))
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
                                    .label(t("Sign in", "前往登录"))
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
                        tf!(
                            "{} is not connected. Connect to select a model.",
                            "{} 尚未连接，连接后即可选择模型。",
                            display_agent.name()
                        ),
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
                                .label(t("Connect now", "立即连接"))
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
                hint(
                    t(
                        "No switchable models for this provider. Using runtime default.",
                        "当前供应商暂无可切换模型，将使用运行时默认模型。",
                    ),
                    cx,
                )
                .text_xs(),
            )
        };

        let reasoning_footer = chat.and_then(|chat| {
            self.render_model_popover_reasoning_footer(
                &slug_owned,
                chat.generation,
                thoughts,
                speeds,
                can_select_model,
                &surfaces,
                weak,
                cx,
            )
        });

        col()
            .debug_selector(|| "model-popover-content".into())
            .w_full()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(body)
            .children(reasoning_footer)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_model_popover_reasoning_footer(
        &self,
        slug: &str,
        generation: Uuid,
        thoughts: Option<&Arc<SelectConfig>>,
        speeds: Option<&Arc<SelectConfig>>,
        can_select: bool,
        surfaces: &Surfaces,
        weak: WeakEntity<Self>,
        cx: &App,
    ) -> Option<Div> {
        if thoughts.is_none() && speeds.is_none() {
            return None;
        }

        let thought_section = thoughts.map(|thoughts| {
            let wrap = thoughts.choices.len() > 5;
            let config_id = thoughts.id.clone();
            let current = thoughts.current.clone();
            let pills = thoughts.choices.iter().enumerate().map(|(idx, choice)| {
                let selected = choice.value == current;
                let value = choice.value.clone();
                let name = choice.name.clone();
                let weak_click = weak.clone();
                let slug_click = slug.to_owned();
                let config_id_click = config_id.clone();
                div()
                    .id(("model-popover-thought", idx))
                    .debug_selector(move || format!("model-popover-thought-{idx}"))
                    .role(Role::Tab)
                    .aria_label(tf!("Thinking effort · {name}", "思考程度 · {name}"))
                    .when(!wrap, |d| d.flex_1().min_w_0())
                    .h(px(26.))
                    .px_2()
                    .rounded(px(6.5))
                    .border_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .whitespace_nowrap()
                    .when(selected, |d| {
                        d.bg(cx.theme().ring.opacity(0.15))
                            .border_color(cx.theme().ring.opacity(0.28))
                            .text_color(cx.theme().foreground)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |d| {
                        d.border_color(transparent_black())
                            .text_color(surfaces.soft)
                            .when(can_select, |d| {
                                d.cursor_pointer().hover(|s| {
                                    s.bg(surfaces.tint).text_color(cx.theme().foreground)
                                })
                            })
                    })
                    .when(!can_select, |d| d.opacity(0.55))
                    .when(can_select && !selected, |d| {
                        d.on_click(move |_, w, cx| {
                            let action = ChatAction::SetConfig(
                                slug_click.clone(),
                                generation,
                                config_id_click.clone(),
                                value.clone(),
                            );
                            let _ = weak_click.update(cx, |s, cx| {
                                s.click(Click::Chat(action.clone()), w, cx);
                            });
                        })
                    })
                    .child(div().min_w_0().truncate().child(name))
            });

            col()
                .debug_selector(|| "model-popover-thoughts".into())
                .w_full()
                .gap_1p5()
                .child(
                    row()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(gpui::assets::IconName::Brain)
                                .with_size(px(13.))
                                .text_color(surfaces.sub),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.soft)
                                .child(t("Thinking Effort", "思考程度")),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .p(px(3.))
                        .gap(px(2.))
                        .rounded(px(9.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .when(wrap, |r| r.flex_wrap())
                        .children(pills),
                )
        });

        let speed_section = speeds.map(|speeds| {
            let inline = speeds.choices.len() == 2;
            let fast_on = speeds.current.0.as_ref() != "default";
            let config_id = speeds.id.clone();
            let current = speeds.current.clone();
            let pills = speeds.choices.iter().enumerate().map(|(idx, choice)| {
                let selected = choice.value == current;
                let value = choice.value.clone();
                let name = choice.name.clone();
                let weak_click = weak.clone();
                let slug_click = slug.to_owned();
                let config_id_click = config_id.clone();
                div()
                    .id(("model-popover-speed", idx))
                    .debug_selector(move || format!("model-popover-speed-{idx}"))
                    .role(Role::Tab)
                    .aria_label(tf!("Speed mode · {name}", "速度模式 · {name}"))
                    .when(!inline, |d| d.flex_1().min_w_0())
                    .h(px(if inline { 24. } else { 26. }))
                    .px_2p5()
                    .rounded(px(6.5))
                    .border_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .whitespace_nowrap()
                    .when(selected, |d| {
                        d.bg(cx.theme().ring.opacity(0.15))
                            .border_color(cx.theme().ring.opacity(0.28))
                            .text_color(cx.theme().foreground)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |d| {
                        d.border_color(transparent_black())
                            .text_color(surfaces.soft)
                            .when(can_select, |d| {
                                d.cursor_pointer().hover(|s| {
                                    s.bg(surfaces.tint).text_color(cx.theme().foreground)
                                })
                            })
                    })
                    .when(!can_select, |d| d.opacity(0.55))
                    .when(can_select && !selected, |d| {
                        d.on_click(move |_, w, cx| {
                            let action = ChatAction::SetConfig(
                                slug_click.clone(),
                                generation,
                                config_id_click.clone(),
                                value.clone(),
                            );
                            let _ = weak_click.update(cx, |s, cx| {
                                s.click(Click::Chat(action.clone()), w, cx);
                            });
                        })
                    })
                    .child(div().min_w_0().truncate().child(name))
            });

            let label = row()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(gpui::assets::IconName::Zap)
                        .with_size(px(13.))
                        .text_color(if fast_on {
                            cx.theme().ring
                        } else {
                            surfaces.sub
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(surfaces.soft)
                        .child(t("Speed", "速度模式")),
                );
            let track = row()
                .p(px(3.))
                .gap(px(2.))
                .rounded(px(9.))
                .bg(surfaces.inset)
                .border_1()
                .border_color(surfaces.line)
                .when(!inline, |r| r.w_full())
                .children(pills);

            if inline {
                row()
                    .debug_selector(|| "model-popover-speeds".into())
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(label)
                    .child(track)
                    .into_any_element()
            } else {
                col()
                    .debug_selector(|| "model-popover-speeds".into())
                    .w_full()
                    .gap_1p5()
                    .child(label)
                    .child(track)
                    .into_any_element()
            }
        });

        Some(
            col()
                .debug_selector(|| "model-popover-reasoning-footer".into())
                .w_full()
                .px_3()
                .py_2p5()
                .gap_2()
                .border_t_1()
                .border_color(surfaces.line)
                .children(thought_section)
                .children(speed_section),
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
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let warning = surfaces.warning;
        let (name, icon) = mode_presentation(
            modes.current.0.as_ref(),
            current.map(|c| c.name.as_str()),
            warning,
        );
        let tooltip = current
            .and_then(|c| c.description.as_deref())
            .unwrap_or_else(|| {
                t(
                    "Select permission mode for this session",
                    "选择当前会话的权限模式",
                )
            });
        let mode_icon = icon
            .with_size(px(14.))
            .flex_shrink_0()
            .when(!enabled, |icon| icon.opacity(0.45));
        let button = Button::new(SharedString::from(format!("chat-mode-{}", task.slug)))
            .small()
            .ghost()
            .child(
                row()
                    .items_center()
                    .gap_1p5()
                    .child(mode_icon)
                    .child(div().max_w(px(104.)).truncate().child(name.to_owned()))
                    .child(
                        Icon::new(gpui::assets::IconName::ChevronDown)
                            .with_size(px(12.))
                            .flex_shrink_0()
                            .when(enabled, |icon| icon.text_color(surfaces.sub)),
                    ),
            )
            .accessibility_label(tf!("Permission mode · {name}", "权限模式 · {name}"))
            .tooltip(tooltip.to_owned());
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
                            let (name, icon) = mode_presentation(
                                choice.value.0.as_ref(),
                                Some(&choice.name),
                                warning,
                            );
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
                    },
                )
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
            .unwrap_or_else(|| t("Runtime requests tool execution", "运行时请求执行工具"));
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
        let path_prefix = t("Path: ", "路径　");
        details.retain(|detail| {
            !paths
                .iter()
                .any(|path| detail.strip_prefix(path_prefix) == Some(path))
        });
        if !paths.is_empty() {
            details.push(tf!("Locations: {}", "文件位置　{}", paths.join(" · ")));
        }
        let choices = p.options.iter().enumerate().map(|(i, option)| {
            let caption = permission_caption(&p.options, i, task.agent.name());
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
                self.is_processing() || self.connected_chat_busy(cx),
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
                                    label(
                                        ("acp-approval", index),
                                        tf!("Approval needed · {title}", "请求审批 · {title}"),
                                    )
                                    .flex_1()
                                    .min_w_0(),
                                ),
                        )
                        .when_some(operation, |d, operation| {
                            d.child(
                                hint(tf!("Operation: {operation}", "操作类型　{operation}"), cx)
                                    .px_1p5(),
                            )
                        })
                        .child(
                            label(
                                ("acp-approval-root", index),
                                tf!(
                                    "Workspace: {}",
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
                                    t(
                                        "Runtime did not provide specific file or command scope",
                                        "运行时未提供具体文件或命令范围",
                                    )
                                    .into()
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
                effects::glass_card_shadow(dark),
                dark,
            )),
            SharedString::from(format!("approval-enter-{}", permission.token)),
        )
    }
}

fn mode_presentation<'a>(id: &str, name: Option<&'a str>, warning: Hsla) -> (&'a str, Icon) {
    use gpui::assets::IconName;
    let (label, icon) = match id {
        "default" | "ask" => (t("Ask to approve", "请求批准"), IconName::Hand),
        "accept-edits" | "workspace" => (t("Accept edits", "接受编辑"), IconName::FilePen),
        "auto" => (t("Auto-approve", "自动审批"), IconName::ShieldCheck),
        "auto-review" => (t("Approve for me", "替我批准"), IconName::ShieldCheck),
        "plan" => (t("Plan mode", "计划模式"), IconName::ClipboardList),
        "full-access" => (t("Full access", "完全访问"), IconName::ShieldAlert),
        _ => (
            name.unwrap_or_else(|| t("Current config", "当前配置")),
            IconName::Shield,
        ),
    };
    (
        label,
        Icon::new(icon).when(id == "full-access", |icon| icon.text_color(warning)),
    )
}

pub(super) fn transcript_area(surface: ChatSurface) -> Stateful<Div> {
    let transcript_selector = surface.id("acp-transcript").to_string();
    col()
        .id(surface.id("acp-transcript"))
        .debug_selector(move || transcript_selector.clone())
        .role(Role::Log)
        .aria_label(if surface.is_compact() {
            t("Collaboration transcript", "协作聊天记录")
        } else {
            t("Chat transcript", "聊天记录")
        })
        .relative()
        .flex_1()
        .min_h_0()
        .gap_2()
        .items_center()
}

pub(super) fn transcript_list<V: 'static>(
    transcript: Stateful<Div>,
    state: &ListState,
    width: f32,
    render_row: impl FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static,
    scroll_up: impl Fn(&mut V) + 'static,
    cx: &Context<V>,
) -> Stateful<Div> {
    let list_state = state.clone();
    transcript
        .on_scroll(cx.listener(move |view, event: &ScrollEvent, _, cx| {
            let viewport = list_state.viewport_bounds();
            if viewport.size.width > px(0.) && viewport.contains(&event.position) {
                return;
            }
            let dy = event.delta.pixel_delta(px(20.)).y;
            if dy != px(0.) {
                list_state.scroll_by(-dy);
                if dy > px(0.) {
                    scroll_up(view);
                }
                cx.notify();
            }
        }))
        .child(
            // Keep padding on the first/last rows instead of on `list(...)`:
            // gpui's `ListState::max_scroll_offset()` omits list padding while
            // `set_offset_from_scrollbar()` includes it, leaving a dead zone at the bottom.
            list(state.clone(), render_row)
                .w(px(width))
                .flex_shrink_0()
                .flex_1()
                .min_h_0(),
        )
        .vertical_scrollbar(state)
}

pub(super) fn composer_frame(
    surface: ChatSurface,
    surfaces: &Surfaces,
    composer_focus: f32,
    cx: &App,
) -> Stateful<Div> {
    let composer_ring = cx.theme().ring;
    let composer_dark = cx.theme().is_dark();
    let composer_radius = px(18.);
    let composer_border =
        composer_glass_border(surfaces, composer_ring, composer_focus, composer_dark);
    let composer_selector = surface.id("chat-composer").to_string();
    col()
        .id(surface.id("chat-composer"))
        .debug_selector(move || composer_selector.clone())
        .flex_shrink_0()
        .px_3p5()
        .pt_3()
        .pb_2p5()
        .gap_2()
        .rounded(composer_radius)
        .bg(effects::frosted_glass_fill(
            surfaces,
            composer_ring,
            composer_dark,
            false,
        ))
        .border_1()
        .border_color(composer_border)
        .shadow(effects::composer_glass_shadows(
            effects::glass_card_shadow(composer_dark),
            composer_focus,
            composer_dark,
        ))
}

pub(super) fn chat_surface() -> Div {
    col()
        .key_context("YiChat")
        .relative()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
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
        .p_3()
        .rounded_t(px(16.))
        .rounded_bl(px(16.))
        .rounded_br(px(5.))
        .border_1()
        .border_color(surfaces.accent_edge)
        .bg(surfaces.bubble)
}

const CHAT_COLUMN_MAX_WIDTH: f32 = 820.;
const CHAT_COLUMN_PADDING: Rems = rems(1.25);

pub(super) fn chat_column() -> Div {
    chat_column_for(ChatSurface::Main)
}

pub(super) fn chat_column_for(_surface: ChatSurface) -> Div {
    col()
        .w_full()
        .min_w_0()
        .max_w(px(CHAT_COLUMN_MAX_WIDTH))
        .mx_auto()
        .px(CHAT_COLUMN_PADDING)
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
        .bg(effects::frosted_glass_fill(surfaces, ring, dark, true))
        .shadow(effects::composer_glass_shadows(
            effects::glass_card_shadow(dark),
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
        "已完成" | "已完成 · 未读" | "Completed" | "Done · Unread" => surfaces.positive,
        "失败" | "有错误" | "未找到" | "已中断" | "Failed" | "Error" | "Not found"
        | "Interrupted" => surfaces.negative,
        "待审批" | "待回答" | "已取消" | "Needs approval" | "Needs answer" | "Cancelled" => {
            surfaces.warning
        }
        "已归档" | "已移除" | "Archived" | "Removed" => surfaces.sub,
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
    dock_h: f32,
    cx: &mut Context<Workspace>,
) -> Div {
    let has_messages = chat.is_some_and(|chat| !chat.entries.is_empty());
    let slug = task.slug.clone();
    // Reserve the floating dock height at the bottom so scrolling transcript
    // text clips cleanly above the composer instead of painting an opaque veil
    // over the translucent frosted-glass pane (which would double-composite
    // `surfaces.content` into a visible bright band).
    col()
        .relative()
        .size_full()
        .min_h_0()
        .overflow_hidden()
        .when(has_messages, |d| d.pb(px(dock_h)))
        .child(effects::fade_in(
            transcript.overflow_hidden(),
            SharedString::from(format!("{}-{}", surface.id("chat-enter"), task.slug)),
            Duration::from_millis(220),
        ))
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
        .aria_label(t("Scroll to bottom", "回到底部"))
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
                    label(surface.id("chat-unread"), t("New messages", "有新消息"))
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
                .tooltip(|w, cx| Tooltip::new(t("Scroll to bottom", "回到底部")).build(w, cx))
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
        return t("New session", "新会话").into();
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
        || lower.contains("unauthenticated")
        || lower.contains("auth_required")
        || lower.contains("authentication required")
        || lower.contains("login required")
        || lower.contains("login expired")
        || lower.contains("not logged in")
        || lower.contains("login failed")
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
        _ => t("[Non-text content]", "［非文本内容］").into(),
    }
}

fn file_locations(locations: &[ToolCallLocation]) -> Vec<String> {
    locations
        .iter()
        .map(|location| match location.line {
            Some(line) => tf!(
                "{} (line {line})",
                "{}（第 {line} 行）",
                location.path.display()
            ),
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

pub(super) fn permission_caption<'a>(
    options: &'a [agent_client_protocol::v1::schema::PermissionOption],
    index: usize,
    agent: &str,
) -> &'a str {
    let option = &options[index];
    if options
        .iter()
        .enumerate()
        .any(|(other, choice)| other != index && choice.kind == option.kind)
    {
        return &option.name;
    }
    match option.kind {
        PermissionOptionKind::AllowOnce => t("Allow once", "允许一次"),
        PermissionOptionKind::AllowAlways if agent == Agent::CodexChat.name() => {
            t("Always allow in session", "本会话持续允许")
        }
        PermissionOptionKind::AllowAlways => t("Always allow", "持续允许"),
        PermissionOptionKind::RejectOnce => t("Reject once", "拒绝一次"),
        PermissionOptionKind::RejectAlways => t("Always reject", "持续拒绝"),
        _ => &option.name,
    }
}

pub(super) fn scope(input: Option<&serde_json::Value>) -> Vec<String> {
    let Some(input) = input else {
        return Vec::new();
    };
    if let Some(text) = input.as_str() {
        return vec![text.into()];
    }
    [
        ("command", t("Command", "命令")),
        ("cmd", t("Command", "命令")),
        ("args", t("Args", "参数")),
        ("cwd", t("Directory", "目录")),
        ("directory", t("Directory", "目录")),
        ("path", t("Path", "路径")),
        ("paths", t("Path", "路径")),
        ("filePath", t("Path", "路径")),
        ("file_path", t("Path", "路径")),
        ("grantRoot", t("Grant root", "授权目录")),
        ("reason", t("Reason", "原因")),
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
        Some(tf!("{label}: {text}", "{label}　{text}"))
    })
    .collect()
}

fn tool_kind(kind: agent_client_protocol::v1::schema::ToolKind) -> String {
    use agent_client_protocol::v1::schema::ToolKind::*;
    match kind {
        Read => t("Read", "读取"),
        Edit => t("Edit", "编辑"),
        Delete => t("Delete", "删除"),
        Move => t("Move", "移动"),
        Search => t("Search", "搜索"),
        Execute => t("Run command", "执行命令"),
        Think => t("Think", "思考"),
        Fetch => t("Fetch", "获取"),
        _ => t("Other", "其他操作"),
    }
    .into()
}

fn tool_status(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => t("Pending", "待处理"),
        ToolCallStatus::InProgress => t("Running", "执行中"),
        ToolCallStatus::Completed => t("Completed", "已完成"),
        ToolCallStatus::Failed => t("Failed", "失败"),
        _ => t("Unknown", "状态未知"),
    }
}

impl Workspace {
    fn composer_input(&self, cx: &Context<Self>) -> Div {
        self.composer_input_for(ChatSurface::Main, cx)
    }

    fn composer_input_for(&self, surface: ChatSurface, cx: &Context<Self>) -> Div {
        let popup_active = self.chats.popup.is_open() && self.chats.popup_surface == surface;
        // Cancel `Textarea`'s built-in horizontal editor padding (`Size::Medium.input_px()`)
        // so the text column aligns flush with attachment thumbnails and composer toolbar edges.
        let inset = gpui::component::Size::Medium.input_px();
        div()
            .debug_selector(move || format!("{}-input-wrap", surface.id("chat-composer")))
            .mx(-inset)
            .key_context(if popup_active {
                "YiChatInput YiChatPopup"
            } else {
                "YiChatInput"
            })
            .on_action(cx.listener(|s, _: &PopupUp, _, cx| s.move_composer_popup(-1, cx)))
            .on_action(cx.listener(|s, _: &PopupDown, _, cx| s.move_composer_popup(1, cx)))
            .on_action(cx.listener(|s, _: &PopupConfirm, w, cx| {
                if !s.confirm_composer_popup(false, w, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|s, _: &PopupConfirmEnter, w, cx| {
                let allow_noop_submit = s.settings.general.send_key == SendKey::Enter;
                if !s.confirm_composer_popup(allow_noop_submit, w, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|s, _: &PopupDismiss, _, cx| s.dismiss_composer_popup(cx)))
            .on_action(cx.listener(move |s, _: &SendChat, w, cx| {
                if s.chats.popup.is_open()
                    && s.chats.popup_surface == surface
                    && s.confirm_composer_popup(true, w, cx)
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

    fn is_noop_popup_insert(&self, item: &PopupItem, cx: &App) -> bool {
        let Some(trigger) = self.chats.popup.trigger.as_ref() else {
            return false;
        };
        if trigger.kind == composer::TriggerKind::Mention {
            return false;
        }
        let PopupAction::Insert(replacement) = &item.action else {
            return false;
        };
        let surface = self.chats.popup_surface;
        if surface == ChatSurface::Main && self.view.library.active_group().is_some() {
            return false;
        }
        let input = self.chat_surface_input(surface).read(cx);
        let value = input.value();
        composer::detect_trigger(&value, input.cursor()).as_ref() == Some(trigger)
            && value.get(trigger.range.clone()) == Some(replacement.as_str())
    }

    pub(super) fn confirm_composer_popup(
        &mut self,
        allow_noop_submit: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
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
            if allow_noop_submit && self.is_noop_popup_insert(&item, cx) {
                self.dismiss_composer_popup(cx);
                return false;
            }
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
            .is_some_and(|chat| chat.core.phase.accepts_input());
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
        let slash_open = self
            .chats
            .popup
            .trigger
            .as_ref()
            .is_some_and(|t| t.kind == composer::TriggerKind::Slash);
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
            Some(composer::TriggerKind::Slash) if !slash_open && self.connection.is_none() => {
                use yi_engine::extensions::Extensions;
                let slug = self
                    .chat_surface_task(surface)
                    .map(|task| task.slug.clone());
                if let Some(chat) = slug.and_then(|slug| self.chats.tasks.get_mut(&slug)) {
                    chat.workbench_skills = Extensions::load(&self.ui_state_dir)
                        .and_then(|config| config.enabled_skills(&self.ui_state_dir, None))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|s| AvailableCommand::new(s.name, s.description))
                        .collect();
                }
            }
            Some(composer::TriggerKind::Mention) => self.sync_references(cx),
            Some(composer::TriggerKind::Context) => self.ensure_workspace_file_index(cx),
            _ => {}
        }
    }

    fn ensure_workspace_file_index(&mut self, cx: &mut Context<Self>) {
        if self.connection.is_some() {
            return;
        }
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
            let mut consult_items: Vec<references::Row> = Vec::new();
            if surface == ChatSurface::Main
                && self.connection.is_none()
                && let Some(task) = self.chat_surface_task(surface)
                && !task.is_group_member()
            {
                let q = trigger.query.to_lowercase();
                for bot in &self.view.library.global_bots {
                    if task.bot_id == Some(bot.id) {
                        continue;
                    }
                    if q.is_empty() || bot.name.to_lowercase().contains(&q) {
                        consult_items.push(references::Row::Ready(PopupItem {
                            label: format!("@{}", bot.name),
                            detail: t(
                                "Ad-hoc consult in side panel (stays 1v1)",
                                "在右侧唤起即席会诊（保持当前单聊）",
                            )
                            .into(),
                            badge: Some(t("Consult", "即席会诊")),
                            icon: gpui::assets::IconName::Bot,
                            action: PopupAction::Insert(format!("@{} ", bot.name)),
                        }));
                    }
                }
            }
            let base: std::rc::Rc<[references::Row]> = if trigger.query.is_empty() {
                references::categories(self)
            } else {
                self.chats
                    .popup
                    .references
                    .as_ref()
                    .map(|c| c.matches.clone())
                    .unwrap_or_default()
            };
            if consult_items.is_empty() {
                return base;
            }
            consult_items.extend(base.iter().cloned());
            return consult_items.into();
        }
        let Some(task) = self.chat_surface_task(surface) else {
            return Default::default();
        };
        if trigger.kind == composer::TriggerKind::Slash {
            let Some(chat) = self.chats.tasks.get(&task.slug) else {
                return Default::default();
            };
            let mut items = composer::build_slash_items(
                &trigger.query,
                task.agent,
                self.view.is_git,
                &chat.available_commands,
                &chat.workbench_skills,
            );
            if self.connection.is_some() {
                items.retain(|item| {
                    !matches!(
                        item.action,
                        PopupAction::Local(
                            LocalCommand::OpenFiles
                                | LocalCommand::OpenTerminal
                                | LocalCommand::OpenReview
                        )
                    )
                });
            }
            return ready(items);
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
            .filter(|c| c.generation == generation && !c.core.phase.is_opening())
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
            && chat.core.phase == Phase::Idle
            && !has_queue
            && self.settings.can_use_provider(agent);
        if can_inline {
            let prompt_text = prompt_text
                .strip_prefix(REGENERATE_DISPLAY_PREFIX)
                .or_else(|| prompt_text.strip_prefix(REGENERATE_DISPLAY_PREFIX_EN))
                .or_else(|| {
                    (prompt_text == REGENERATE_DISPLAY_PREFIX.trim_end()
                        || prompt_text == REGENERATE_DISPLAY_PREFIX_EN.trim_end())
                    .then_some("")
                })
                .unwrap_or(prompt_text);
            let wire_text = format!("{}{prompt_text}", regenerate_prompt_prefix());
            let display = format!("{}{prompt_text}", regenerate_display_prefix());
            let previews = details.map_or_else(Vec::new, |details| details.images.clone());
            if let Some(chat) = self.chats.tasks.get_mut(slug)
                && chat.start_prompt_with_display(
                    wire_text,
                    display,
                    attachments,
                    previews,
                    Some((Uuid::new_v4(), false)),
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
                tf!(
                    "{} is currently unavailable. Please check Provider settings.",
                    "{} 当前不可用，请在供应商设置中检查。",
                    agent.name()
                ),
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
            Some(fork) => tf!(
                "{}{}Based on the context above, please regenerate a reply for the following request (provide a fresh approach or a better solution):\n\n{prompt_text}",
                "{}{}请基于以上上下文，针对以下请求重新生成回复（提供新的实现思路或更优方案）：\n\n{prompt_text}",
                fork.context_prompt,
                fork_prompt_delimiter()
            ),
            None => prompt_text.to_owned(),
        };
        let new_slug = format!("fork-{}", Uuid::new_v4().simple());
        let title = build_fork_title(&origin_name, t("Regenerated", "重生成"));
        if let Err(error) =
            self.chats
                .queue_first_prompt_with_attachments(&new_slug, wire_prompt, attachments)
        {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "Failed to create regenerated session · {error:#}",
                    "无法创建重生成会话 · {error:#}"
                ),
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
                tf!(
                    "{} is currently unavailable. Please check Provider settings.",
                    "{} 当前不可用，请在供应商设置中检查。",
                    agent.name()
                ),
                cx,
            );
            return;
        }
        let Some(chat) = self
            .chats
            .tasks
            .get(slug)
            .filter(|c| c.generation == generation && !c.core.phase.is_opening())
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
        let title = build_fork_title(&origin_name, t("Fork", "分叉"));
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
                        tf!(
                            "Failed to insert reference: {error}",
                            "插入引用失败：{error}"
                        ),
                        cx,
                    );
                }
            }
            PopupAction::Insert(replacement) => {
                let already_applied = trigger.kind != composer::TriggerKind::Mention
                    && input_entity.read(cx).value().get(trigger.range.clone())
                        == Some(replacement.as_str());
                if already_applied {
                    input_entity.update(cx, |input, cx| input.focus(w, cx));
                } else {
                    input_entity.update(cx, |input, cx| {
                        input.focus(w, cx);
                        input.set_selected_range(trigger.range, cx);
                        input.replace_text_in_range(None, &replacement, w, cx);
                    });
                }
                if trigger.kind != composer::TriggerKind::Mention {
                    let (text, cursor) = {
                        let input = input_entity.read(cx);
                        (input.value().to_string(), input.cursor())
                    };
                    self.chats.popup.dismiss(&text, cursor);
                }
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
            t("Group members", "群聊成员")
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
                                hint(
                                    t(
                                        "↑↓ Navigate · Enter/Tab Confirm · Esc Close",
                                        "↑↓ 选择 · Enter/Tab 确认 · Esc 关闭",
                                    ),
                                    cx,
                                )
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
                            t("Searching workspace…", "正在搜索工作台…")
                        } else {
                            t("No matching items", "没有匹配项")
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
                                            .child(hint(t("Message expired", "消息已失效"), cx));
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
const FORK_CONTEXT_HEADER_EN: &str = "[Forked Session Context]\n";
use yi_engine::session_messages::{FORK_PROMPT_DELIMITER, FORK_PROMPT_DELIMITER_EN};

fn fork_prompt_delimiter() -> &'static str {
    t(FORK_PROMPT_DELIMITER_EN, FORK_PROMPT_DELIMITER)
}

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
                t("User", "用户")
            } else {
                t("Assistant", "助手")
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
    let mut out = if is_zh() {
        let mut s = format!(
            "{FORK_CONTEXT_HEADER}以下为从原会话「{origin_name}」分叉前的历史对话（共 {total} 条消息"
        );
        if omitted > 0 {
            s.push_str(&format!("，已省略最早 {omitted} 条"));
        }
        s.push_str("），请基于此上下文继续或探索新的实现方案：\n\n");
        s
    } else {
        let mut s = format!(
            "{FORK_CONTEXT_HEADER_EN}Below is the prior conversation forked from \"{origin_name}\" ({total} messages"
        );
        if omitted > 0 {
            s.push_str(&format!(", earliest {omitted} omitted"));
        }
        s.push_str("). Continue or explore a new approach based on this context:\n\n");
        s
    };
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
    let (header, stripped) = if let Some(rest) = raw.strip_prefix(FORK_CONTEXT_HEADER) {
        (FORK_CONTEXT_HEADER, rest)
    } else {
        (
            FORK_CONTEXT_HEADER_EN,
            raw.strip_prefix(FORK_CONTEXT_HEADER_EN)?,
        )
    };
    let (body, user_prompt) = stripped
        .split_once(FORK_PROMPT_DELIMITER)
        .or_else(|| stripped.split_once(FORK_PROMPT_DELIMITER_EN))
        .or_else(|| stripped.rsplit_once("\n\n---\n\n"))?;
    let context_prompt = format!("{header}{body}");
    let intro = body.lines().next().unwrap_or_default();
    let origin_name = intro
        .split_once("原会话「")
        .and_then(|(_, rest)| rest.split_once('」'))
        .or_else(|| {
            intro
                .split_once("forked from \"")
                .and_then(|(_, rest)| rest.split_once('"'))
        })
        .map(|(name, _)| name.to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| t("Original session", "原会话").to_owned());
    let parsed_total = intro
        .split_once("共 ")
        .and_then(|(_, rest)| rest.split_once(" 条消息"))
        .or_else(|| {
            intro
                .split_once('(')
                .and_then(|(_, rest)| rest.split_once(" messages"))
        })
        .and_then(|(n, _)| n.trim().parse::<usize>().ok());
    let omitted_count = intro
        .split_once("已省略最早 ")
        .and_then(|(_, rest)| rest.split_once(" 条"))
        .or_else(|| {
            intro
                .split_once("earliest ")
                .and_then(|(_, rest)| rest.split_once(" omitted"))
        })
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
            "[用户]" | "[User]" => {
                flush(current_speaker, &mut current_lines, &mut turns);
                current_speaker = Some(t("User", "用户"));
            }
            "[助手]" | "[Assistant]" => {
                flush(current_speaker, &mut current_lines, &mut turns);
                current_speaker = Some(t("Assistant", "助手"));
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
        out.push_str(t("\n… (truncated)", "\n…（已截断）"));
        out
    }
}

fn build_fork_title(origin_name: &str, suffix: &str) -> String {
    let base = origin_name
        .trim()
        .trim_end_matches(" · 分叉")
        .trim_end_matches(" · 重生成")
        .trim_end_matches(" · 重试")
        .trim_end_matches(" · Fork")
        .trim_end_matches(" · Regenerated")
        .trim_end_matches(" · Retry")
        .trim();
    let base = if base.is_empty() {
        t("Session", "会话")
    } else {
        base
    };
    let tail = format!(" · {suffix}");
    let max_base = 80usize.saturating_sub(tail.chars().count());
    let trimmed: String = base.chars().take(max_base).collect();
    format!("{trimmed}{tail}")
}

#[cfg(test)]
mod unread_tests {
    use super::{PendingSeverity, PendingTarget, SessionStatus, select_pending_queue};
    use crate::{
        agent::Agent,
        store::{Checkout, Conversation, Group, GroupMember, SessionLaunch, Store},
    };
    use agent_client_protocol::v1::schema::StopReason;
    use std::collections::{BTreeSet, HashMap};
    use uuid::Uuid;
    use yi_session::{Input, Session, worker::Request};

    fn test_session() -> (Session, TestInbox) {
        let (session, inbox, _) = Session::connected(Uuid::new_v4());
        (session, TestInbox(inbox))
    }

    struct TestInbox(async_channel::Receiver<Request>);

    impl TestInbox {
        fn try_recv_input(&self) -> Option<Input> {
            while let Ok(request) = self.0.try_recv() {
                if let Request::Send(input, _) = request {
                    return Some(input);
                }
            }
            None
        }
    }

    #[test]
    fn pending_queue_prefers_earliest_unread_in_current_workspace_then_cross_workspace()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("demo");
        std::fs::create_dir(&project_dir)?;
        let mut store = Store::open(temp.path().join("data"))?;
        store.add_with_name(&project_dir, None)?;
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
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws0,
            "s-early".into(),
            "侧栏交互".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        store.create_workspace(p, "会话恢复".into(), Checkout::Project)?;
        let ws1 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws1,
            "r-early".into(),
            "历史回放".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws1,
            "r-later".into(),
            "缓存校验".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        store.select_session("s-active")?;
        let active = PendingTarget::Session("s-active".into());
        let empty_mentions = BTreeSet::new();
        let mut statuses = HashMap::from([
            ("r-early".to_owned(), (SessionStatus::Unread, Some(10u64))),
            ("s-early".to_owned(), (SessionStatus::Unread, Some(20u64))),
            ("s-later".to_owned(), (SessionStatus::Unread, Some(30u64))),
            ("r-later".to_owned(), (SessionStatus::Unread, Some(40u64))),
        ]);

        let summary =
            select_pending_queue(&store.library, Some(&active), None, &empty_mentions, |s| {
                statuses.get(&s.slug).copied()
            })
            .unwrap();
        assert_eq!(summary.total, 4);
        assert_eq!(summary.attention_count, 0);
        assert_eq!(summary.unread_count, 4);
        assert!(summary.next.same_workspace);
        assert_eq!(
            summary.next.target,
            PendingTarget::Session("s-early".into())
        );
        assert_eq!(summary.next.label, "侧栏交互");

        statuses.remove("s-early");
        statuses.remove("s-later");
        let cross =
            select_pending_queue(&store.library, Some(&active), None, &empty_mentions, |s| {
                statuses.get(&s.slug).copied()
            })
            .unwrap();
        assert_eq!(cross.total, 2);
        assert!(!cross.next.same_workspace);
        assert_eq!(cross.next.target, PendingTarget::Session("r-early".into()));
        assert_eq!(cross.next.context_name, "会话恢复");
        assert_eq!(cross.next.label, "历史回放");

        // Closing a project session excludes it from pending queue until reopened.
        store.close_session("r-early")?;
        let next_after_close =
            select_pending_queue(&store.library, Some(&active), None, &empty_mentions, |s| {
                statuses.get(&s.slug).copied()
            })
            .unwrap();
        assert_eq!(next_after_close.total, 1);
        assert_eq!(
            next_after_close.next.target,
            PendingTarget::Session("r-later".into())
        );
        Ok(())
    }

    #[test]
    fn pending_queue_prioritizes_human_attention_and_cycles_all_types_without_ping_pong()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("demo");
        std::fs::create_dir(&project_dir)?;
        let mut store = Store::open(temp.path().join("data"))?;
        store.add_with_name(&project_dir, None)?;
        let p = store.library.selected.unwrap();

        store.create_workspace(p, "开发".into(), Checkout::Project)?;
        let ws0 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws0,
            "idle".into(),
            "空闲会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        store.create_session(
            &ws0,
            "ws0-unread".into(),
            "已完成".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws0,
            "ws0-side".into(),
            "边栏协助".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        let task_id = Uuid::new_v4();
        store.create_session(
            &ws0,
            "sched-fail".into(),
            "每周四写周报".into(),
            Agent::CodexChat,
            SessionLaunch::Scheduled(task_id),
        )?;

        store.create_workspace(p, "移动端".into(), Checkout::Project)?;
        let ws1 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws1,
            "ws1-approval".into(),
            "安卓打包".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        let member_slug = GroupMember::new_slug();
        let member = GroupMember::new(member_slug.clone(), "成员A".into());
        let member_session =
            Conversation::group_member(member_slug, member.name.clone(), Agent::CodexChat, None);
        let group_id = Uuid::new_v4();
        let group = Group {
            id: group_id,
            name: "架构评审".into(),
            host: Some(member.slug.clone()),
            members: vec![member.clone()],
        };
        store.save_group(&ws0, group, vec![member_session])?;

        store.select_session("idle")?;
        let empty_mentions = BTreeSet::new();
        let statuses = HashMap::from([
            (
                "ws1-approval".to_owned(),
                (SessionStatus::Approval, Some(10u64)),
            ),
            (member.slug.clone(), (SessionStatus::Question, Some(20u64))),
            (
                "ws0-side".to_owned(),
                (SessionStatus::Question, Some(25u64)),
            ),
            (
                "sched-fail".to_owned(),
                (SessionStatus::Failed, Some(30u64)),
            ),
            ("ws0-unread".to_owned(), (SessionStatus::Unread, Some(5u64))),
        ]);

        // Starting from idle session in ws0: human attention wins over same-workspace unread.
        let mut active = PendingTarget::Session("idle".into());
        let first =
            select_pending_queue(&store.library, Some(&active), None, &empty_mentions, |s| {
                statuses.get(&s.slug).copied()
            })
            .unwrap();
        assert_eq!(first.total, 5);
        assert_eq!(first.attention_count, 4);
        assert_eq!(first.unread_count, 1);
        assert_eq!(first.next.severity, PendingSeverity::NeedsAttention);
        assert_eq!(
            first.next.target,
            PendingTarget::Session("ws1-approval".into())
        );

        // Repeatedly clicking cycles through all 5 items in deterministic order and wraps back.
        let mut visited = Vec::new();
        active = first.next.target.clone();
        visited.push(active.clone());
        for _ in 0..5 {
            match &active {
                PendingTarget::Session(slug) => store.select_session(slug)?,
                PendingTarget::Group(id) => store.select_group(Some(*id))?,
            }
            let summary =
                select_pending_queue(&store.library, Some(&active), None, &empty_mentions, |s| {
                    statuses.get(&s.slug).copied()
                })
                .unwrap();
            active = summary.next.target;
            visited.push(active.clone());
        }
        assert_eq!(
            visited,
            vec![
                PendingTarget::Session("ws1-approval".into()),
                PendingTarget::Group(group_id),
                PendingTarget::Session("ws0-side".into()),
                PendingTarget::Session("sched-fail".into()),
                PendingTarget::Session("ws0-unread".into()),
                PendingTarget::Session("ws1-approval".into()),
            ]
        );

        // When only 1 pending item exists and user is already viewing it, button hides.
        let single = HashMap::from([(
            "ws1-approval".to_owned(),
            (SessionStatus::Approval, Some(10u64)),
        )]);
        store.select_session("ws1-approval")?;
        assert!(
            select_pending_queue(
                &store.library,
                Some(&PendingTarget::Session("ws1-approval".into())),
                None,
                &empty_mentions,
                |s| single.get(&s.slug).copied(),
            )
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn pending_queue_includes_running_sessions_at_lowest_priority_for_cycling() -> anyhow::Result<()>
    {
        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("demo");
        std::fs::create_dir(&project_dir)?;
        let mut store = Store::open(temp.path().join("data"))?;
        store.add_with_name(&project_dir, None)?;
        let p = store.library.selected.unwrap();

        store.create_workspace(p, "开发".into(), Checkout::Project)?;
        let ws0 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws0,
            "idle".into(),
            "空闲会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        store.create_session(
            &ws0,
            "run-1".into(),
            "任务一".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws0,
            "run-2".into(),
            "任务二".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        store.create_workspace(p, "移动端".into(), Checkout::Project)?;
        let ws1 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws1,
            "ws1-unread".into(),
            "已完成".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        let member_unread = GroupMember::new(GroupMember::new_slug(), "成员未读".into());
        let member_running = GroupMember::new(GroupMember::new_slug(), "成员运行".into());
        let group_id = Uuid::new_v4();
        store.save_group(
            &ws0,
            Group {
                id: group_id,
                name: "联调群".into(),
                host: Some(member_unread.slug.clone()),
                members: vec![member_unread.clone(), member_running.clone()],
            },
            vec![
                Conversation::group_member(
                    member_unread.slug.clone(),
                    member_unread.name.clone(),
                    Agent::CodexChat,
                    None,
                ),
                Conversation::group_member(
                    member_running.slug.clone(),
                    member_running.name.clone(),
                    Agent::CodexChat,
                    None,
                ),
            ],
        )?;

        store.select_session("idle")?;
        let empty_mentions = BTreeSet::new();

        // 1. Cross-workspace Unread still outranks same-workspace Running; group prefers Unread over Running.
        let mixed = HashMap::from([
            ("run-1".to_owned(), (SessionStatus::Running, Some(1u64))),
            (
                "ws1-unread".to_owned(),
                (SessionStatus::Unread, Some(10u64)),
            ),
            (
                member_unread.slug.clone(),
                (SessionStatus::Unread, Some(20u64)),
            ),
            (
                member_running.slug.clone(),
                (SessionStatus::Running, Some(2u64)),
            ),
        ]);
        let mixed_summary = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("idle".into())),
            None,
            &empty_mentions,
            |s| mixed.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(mixed_summary.total, 3);
        assert_eq!(mixed_summary.attention_count, 0);
        assert_eq!(mixed_summary.unread_count, 2);
        assert_eq!(mixed_summary.running_count, 1);
        assert_eq!(mixed_summary.next.severity, PendingSeverity::Unread);
        assert_eq!(
            mixed_summary.next.target,
            PendingTarget::Session("ws1-unread".into())
        );

        // 2. When only Running sessions exist, clicking cycles through all of them.
        let running_only = HashMap::from([
            ("run-1".to_owned(), (SessionStatus::Running, Some(10u64))),
            ("run-2".to_owned(), (SessionStatus::Running, Some(20u64))),
        ]);
        let from_run2 = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("run-2".into())),
            None,
            &empty_mentions,
            |s| running_only.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(from_run2.total, 2);
        assert_eq!(from_run2.running_count, 2);
        assert_eq!(from_run2.next.severity, PendingSeverity::Running);
        assert_eq!(
            from_run2.next.target,
            PendingTarget::Session("run-1".into())
        );

        let from_run1 = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("run-1".into())),
            None,
            &empty_mentions,
            |s| running_only.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(
            from_run1.next.target,
            PendingTarget::Session("run-2".into())
        );

        // 3. Single running session hides when already viewing it, shows when viewing idle.
        let single_running =
            HashMap::from([("run-1".to_owned(), (SessionStatus::Running, Some(10u64)))]);
        assert!(
            select_pending_queue(
                &store.library,
                Some(&PendingTarget::Session("run-1".into())),
                None,
                &empty_mentions,
                |s| single_running.get(&s.slug).copied(),
            )
            .is_none()
        );
        let from_idle = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("idle".into())),
            None,
            &empty_mentions,
            |s| single_running.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(
            from_idle.next.target,
            PendingTarget::Session("run-1".into())
        );
        Ok(())
    }

    #[test]
    fn pending_queue_prefers_unread_and_attention_while_viewing_running_sessions()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let project_dir = temp.path().join("demo");
        std::fs::create_dir(&project_dir)?;
        let mut store = Store::open(temp.path().join("data"))?;
        store.add_with_name(&project_dir, None)?;
        let p = store.library.selected.unwrap();

        store.create_workspace(p, "开发".into(), Checkout::Project)?;
        let ws0 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws0,
            "idle".into(),
            "空闲会话".into(),
            Agent::CodexChat,
            SessionLaunch::Active,
        )?;
        store.create_session(
            &ws0,
            "run-1".into(),
            "进行中一".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws0,
            "run-2".into(),
            "进行中二".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws0,
            "run-3".into(),
            "进行中三".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws0,
            "side-run".into(),
            "边栏运行".into(),
            Agent::CodexChat,
            SessionLaunch::Background,
        )?;
        store.create_session(
            &ws0,
            "ws0-unread".into(),
            "本工作区已完成".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        store.create_workspace(p, "移动端".into(), Checkout::Project)?;
        let ws1 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws1,
            "ws1-unread".into(),
            "跨工作区已完成".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;
        store.create_session(
            &ws1,
            "ws1-approval".into(),
            "跨工作区待审批".into(),
            Agent::CodexChat,
            SessionLaunch::Regular { activate: false },
        )?;

        store.select_session("run-1")?;
        let empty_mentions = BTreeSet::new();

        // 1. Viewing a Running session when another session is Unread must still prioritize Unread
        //    (not cycle to run-2 and display "Running (3)").
        let statuses = HashMap::from([
            ("run-1".to_owned(), (SessionStatus::Running, Some(10u64))),
            ("run-2".to_owned(), (SessionStatus::Running, Some(20u64))),
            ("run-3".to_owned(), (SessionStatus::Running, Some(30u64))),
            (
                "ws1-unread".to_owned(),
                (SessionStatus::Unread, Some(15u64)),
            ),
            (
                "ws0-unread".to_owned(),
                (SessionStatus::Unread, Some(25u64)),
            ),
        ]);
        let from_run1 = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("run-1".into())),
            None,
            &empty_mentions,
            |s| statuses.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(from_run1.next.severity, PendingSeverity::Unread);
        assert_eq!(
            from_run1.next.target,
            PendingTarget::Session("ws0-unread".into())
        );

        // 2. Viewing idle in main pane with a Running side chat must still prioritize Unread.
        store.select_session("idle")?;
        let side_statuses = HashMap::from([
            ("side-run".to_owned(), (SessionStatus::Running, Some(10u64))),
            ("run-2".to_owned(), (SessionStatus::Running, Some(20u64))),
            ("run-3".to_owned(), (SessionStatus::Running, Some(30u64))),
            (
                "ws1-unread".to_owned(),
                (SessionStatus::Unread, Some(15u64)),
            ),
        ]);
        let from_side_run = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("idle".into())),
            Some(&PendingTarget::Session("side-run".into())),
            &empty_mentions,
            |s| side_statuses.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(from_side_run.next.severity, PendingSeverity::Unread);
        assert_eq!(
            from_side_run.next.target,
            PendingTarget::Session("ws1-unread".into())
        );

        // 3. Cycling actionable items stays within actionable items instead of dropping into Running.
        let mixed_actionable = HashMap::from([
            (
                "ws1-approval".to_owned(),
                (SessionStatus::Approval, Some(10u64)),
            ),
            (
                "ws0-unread".to_owned(),
                (SessionStatus::Unread, Some(20u64)),
            ),
            ("run-1".to_owned(), (SessionStatus::Running, Some(5u64))),
            ("run-2".to_owned(), (SessionStatus::Running, Some(6u64))),
        ]);
        store.select_session("ws0-unread")?;
        let from_last_actionable = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("ws0-unread".into())),
            None,
            &empty_mentions,
            |s| mixed_actionable.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(
            from_last_actionable.next.severity,
            PendingSeverity::NeedsAttention
        );
        assert_eq!(
            from_last_actionable.next.target,
            PendingTarget::Session("ws1-approval".into())
        );

        // 4. When the only actionable item is already being viewed, fall back to Running cycling.
        let single_actionable_and_running = HashMap::from([
            (
                "ws1-approval".to_owned(),
                (SessionStatus::Approval, Some(10u64)),
            ),
            ("run-1".to_owned(), (SessionStatus::Running, Some(20u64))),
            ("run-2".to_owned(), (SessionStatus::Running, Some(30u64))),
        ]);
        store.select_session("ws1-approval")?;
        let fallback_to_running = select_pending_queue(
            &store.library,
            Some(&PendingTarget::Session("ws1-approval".into())),
            None,
            &empty_mentions,
            |s| single_actionable_and_running.get(&s.slug).copied(),
        )
        .unwrap();
        assert_eq!(fallback_to_running.next.severity, PendingSeverity::Running);
        assert_eq!(
            fallback_to_running.next.target,
            PendingTarget::Session("run-1".into())
        );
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
        assert_eq!(parsed_new.turns[0].speaker, "User");
        assert_eq!(parsed_new.turns[0].body, "实现缓存层");
        assert_eq!(parsed_new.turns[1].speaker, "Assistant");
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

    #[gpui::test]
    fn codebuddy_relogin_releases_idle_workers_and_preserves_running_turns(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::CodeBuddyChat).unwrap();
        let idle = store.library.session().unwrap().slug.clone();
        store.commit_draft(&idle, None).unwrap();
        store.new_session(0, 0, Agent::CodeBuddyChat).unwrap();
        let running = store.library.session().unwrap().slug.clone();
        let (workspace, cx) = cx.add_window_view(|w, cx| Workspace::new(root.path().into(), w, cx));
        workspace.update(cx, |ws, _| {
            let chats = &mut ws.chats;
            let chat = chats.tasks.entry(idle.clone()).or_default();
            chat.core.phase = Phase::Idle;
            let generation = chat.generation;
            chats.tasks.entry(running.clone()).or_default().core.phase = Phase::Prompting;
            chats.release_provider(&store.library, Agent::CodeBuddyChat);
            assert_eq!(chats.tasks[&idle].core.phase, Phase::Offline);
            assert_ne!(chats.tasks[&idle].generation, generation);
            assert_eq!(chats.tasks[&running].core.phase, Phase::Prompting);
        });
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
            avatar: None,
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
                avatar: None,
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
                avatar: None,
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
            core: yi_session::Session::new(Phase::Idle),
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
        chat.fallback_model = Some(SavedConfigOption {
            id: SessionConfigId::new("model"),
            value: SessionConfigValueId::new("gemini-4-carbon"),
        });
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

        // Persisted session_config.model also overrides Bot/global defaults after client restart.
        chat.fallback_model = None;
        let mut persisted_bot_task = bot_task.clone();
        persisted_bot_task.session_config.model = Some(SavedConfigOption {
            id: SessionConfigId::new("model"),
            value: SessionConfigValueId::new("gemini-4-carbon"),
        });
        let persisted_fb = fallback_model_config_for(
            &store.library,
            &defaults,
            &known_models,
            &provider_configs,
            &persisted_bot_task,
            &chat,
        )
        .expect("persisted fallback model should exist");
        assert_eq!(persisted_fb.current.0.as_ref(), "gemini-4-carbon");
        assert_eq!(persisted_fb.current_name(), "Gemini 4 Carbon");

        // DefaultConfigStep::Model still produces a SetConfig call when runtime omits models.
        let step = DefaultConfigStep::Model("gemini-4-neon".into());
        assert_eq!(
            step.selection(&chat.config(), chat.supports_fallback_model()),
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
            core: yi_session::Session::new(Phase::Idle),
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
        assert!(
            step.selection(
                &unsupported_chat.config(),
                unsupported_chat.supports_fallback_model()
            )
            .is_none()
        );
    }

    #[test]
    fn new_cli_job_keeps_defaults_for_categories_without_explicit_values() {
        use super::*;
        use yi_engine::cli::ConfigPair;

        let mut defaults = settings::ChatDefaults {
            default_thought_level: settings::DefaultThoughtLevel::High,
            default_full_access: true,
            ..Default::default()
        };
        defaults.set_default_model(Agent::AntigravityChat, Some("deep".into()));
        let (reply, _result) = tokio::sync::oneshot::channel();
        let mut chat = Chat {
            core: yi_session::Session::new(Phase::Idle),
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
                avatar: None,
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
                chat.core.phase = Phase::Idle;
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
                    chat.core.phase = phase;
                    chat.active_turn = Some(ActiveTurn {
                        first_entry: 1,
                        started_at: Instant::now(),
                        finished: None,
                    });
                    chat.send_on_connect = true;
                    let generation = chat.generation;
                    ws.chat_event(&slug, generation, event, w, cx);

                    assert!(ws.chats.tasks[&slug].core.phase == Phase::Idle);
                    let queue = ws.chats.queues.as_ref().unwrap().get(&slug).unwrap();
                    assert_eq!(queue.len(), 1);
                    assert_eq!(queue[0].id, message_id);
                }
            });
        });
    }

    #[gpui::test]
    fn replay_cancellation_applies_only_to_its_turn(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::store::TaskState;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| Workspace::new(unavailable, w, cx));
        workspace.update_in(cx, |ws, w, cx| {
            let slug = "replay";
            let chat = ws.chats.tasks.entry(slug.to_owned()).or_default();
            chat.core.phase = Phase::Connecting;
            let generation = chat.generation;
            for expected in [TaskState::Cancelled, TaskState::Completed] {
                let id = Uuid::new_v4();
                let mut deliver = |record| {
                    ws.deliver_chat(
                        slug,
                        generation,
                        Delivery {
                            record,
                            previous: true,
                        },
                        w,
                        cx,
                    );
                };
                deliver(Record::Posted(Posted {
                    display: "检查进度".into(),
                    notification: false,
                    images: Vec::new(),
                    message: Some(id),
                    group: None,
                    steer: None,
                    at: chrono::Utc::now(),
                }));
                if expected == TaskState::Cancelled {
                    deliver(Record::Cancelling);
                }
                deliver(Record::Finished(
                    acp::Event::End(StopReason::EndTurn),
                    ReplyTiming {
                        completed_at_ms: chrono::Utc::now().timestamp_millis(),
                        elapsed: Duration::from_secs(1),
                        avg_tokens_per_sec: None,
                    },
                ));
                let replies = &ws.chats.tasks[slug].core.replies;
                assert_eq!(replies.completion(id, None).unwrap().state, expected);
            }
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
                chat.core.phase = Phase::Prompting;
                chat.core.record_message(reply_id, None);
                chat.active_turn = Some(ActiveTurn {
                    first_entry: 1,
                    started_at: Instant::now(),
                    finished: None,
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
                    Some("Network interrupted, check result")
                );
                let completion = chat.core.replies.completion(reply_id, None).unwrap();
                assert_eq!(completion.state, crate::store::TaskState::Failed);

                let queue = ws.chats.queues.as_ref().unwrap().get(&first_slug).unwrap();
                assert_eq!(queue.len(), 1);
                assert_eq!(queue[0].id, queued_id);

                let latest = ws.notices.active_toast().expect("failure notice");
                assert_eq!(latest.level, notices::NoticeLevel::Error);
                assert_eq!(latest.title.as_deref(), Some("Reply interrupted"));
                assert!(ws.notices.has_unread_error());
            });
        });
    }

    #[gpui::test]
    fn read_steer_error_clears_pending_indicators_while_keeping_message(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let project_dir = root.path().join("demo");
        std::fs::create_dir(&project_dir).unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.add_with_name(&project_dir, None).unwrap();
        let project_idx = store.library.selected.unwrap();
        store
            .create_workspace(project_idx, "111".into(), crate::store::Checkout::Project)
            .unwrap();
        let ws_111 = store.library.workspace().unwrap().id.clone();
        let first_slug = "ws-111-session".to_owned();
        store
            .create_session(
                &ws_111,
                first_slug.clone(),
                "仿真系统查看".into(),
                Agent::OpenCodeChat,
                crate::store::SessionLaunch::Active,
            )
            .unwrap();
        store
            .create_workspace(project_idx, "开发".into(), crate::store::Checkout::Project)
            .unwrap();
        let ws_dev = store.library.workspace().unwrap().id.clone();
        let second_slug = "ws-dev-session".to_owned();
        store
            .create_session(
                &ws_dev,
                second_slug.clone(),
                "开发会话".into(),
                Agent::OpenCodeChat,
                crate::store::SessionLaunch::Active,
            )
            .unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.chats.queues = Ok(store.open_message_queues().unwrap());
            workspace
        });

        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                let chat = ws.chats.tasks.entry(first_slug.clone()).or_default();
                chat.entries = vec![
                    Entry::Message(RoleInChat::User, None, "第一条问题".into(), None),
                    Entry::Message(
                        RoleInChat::User,
                        None,
                        "插话内容".into(),
                        Some(MessageDetails {
                            steer: Some(SteerStatus::Pending),
                            ..Default::default()
                        }),
                    ),
                ];
                chat.core.phase = Phase::Prompting;
                chat.active_turn = Some(ActiveTurn {
                    first_entry: 1,
                    started_at: Instant::now(),
                    finished: None,
                });
                let generation = chat.generation;

                // Steer fails while first_slug is in the background, then the turn completes.
                ws.chat_event(
                    &first_slug,
                    generation,
                    acp::Event::SteerResult(1, Err("OpenCode 插话失败 (错误码 -32603)".into())),
                    w,
                    cx,
                );
                ws.chat_event(
                    &first_slug,
                    generation,
                    acp::Event::End(StopReason::EndTurn),
                    w,
                    cx,
                );

                let first_task = ws
                    .view
                    .library
                    .sessions()
                    .find(|s| s.slug == first_slug)
                    .unwrap();
                assert_eq!(ws.chats.session_status(first_task), SessionStatus::Failed);
                assert_eq!(
                    crate::ui::navigation::status_group(ws.chats.session_status(first_task)),
                    Some(crate::ui::WorkspaceStatusGroup::Pending)
                );
                let pending = ws
                    .pending_queue_summary()
                    .expect("unread steer warning should appear in pending queue");
                assert_eq!(pending.attention_count, 1);
                assert_eq!(
                    pending.next.target,
                    PendingTarget::Session(first_slug.clone())
                );

                // Selecting first_slug marks the warning read while preserving the error banner.
                store.select_session(&first_slug).unwrap();
                let mut view_first = ws.view.clone();
                view_first.library = store.library.clone();
                assert!(ws.change_chat_selection(&view_first, w, cx));
                ws.view = view_first;

                let first_task = ws
                    .view
                    .library
                    .sessions()
                    .find(|s| s.slug == first_slug)
                    .unwrap();
                assert_eq!(
                    ws.chats.tasks[&first_slug].error.as_deref(),
                    Some("Steer unconfirmed · OpenCode 插话失败 (错误码 -32603)")
                );
                assert_eq!(ws.chats.session_status(first_task), SessionStatus::Ready);
                assert!(
                    crate::ui::navigation::status_group(ws.chats.session_status(first_task))
                        .is_none()
                );
                assert!(ws.pending_queue_summary().is_none());

                // Switching back away must NOT re-trigger either yellow pending indicator.
                store.select_session(&second_slug).unwrap();
                let mut view_second = ws.view.clone();
                view_second.library = store.library.clone();
                assert!(ws.change_chat_selection(&view_second, w, cx));
                ws.view = view_second;

                let first_task = ws
                    .view
                    .library
                    .sessions()
                    .find(|s| s.slug == first_slug)
                    .unwrap();
                assert!(ws.chats.tasks[&first_slug].error.is_some());
                assert_eq!(ws.chats.session_status(first_task), SessionStatus::Ready);
                assert!(
                    crate::ui::navigation::status_group(ws.chats.session_status(first_task))
                        .is_none()
                );
                assert!(ws.pending_queue_summary().is_none());

                // A new background warning later should alert again until read.
                ws.chat_event(
                    &first_slug,
                    generation,
                    acp::Event::PromptError("新的错误".into()),
                    w,
                    cx,
                );
                let first_task = ws
                    .view
                    .library
                    .sessions()
                    .find(|s| s.slug == first_slug)
                    .unwrap();
                assert_eq!(ws.chats.session_status(first_task), SessionStatus::Failed);
                assert_eq!(
                    ws.pending_queue_summary().map(|s| s.attention_count),
                    Some(1)
                );
            });
        });
    }

    #[test]
    fn steer_cancellation_confirms_replied_steers_and_suppresses_false_cancel_errors() {
        use super::*;

        fn deliver(chat: &mut Chat, entry: usize, error: &str) -> Option<String> {
            let event = acp::Event::SteerResult(entry, Err(error.into()));
            let Effect::Steer(_, outcome) = chat.apply_delivery(&event.into()) else {
                panic!("缺少插话结果")
            };
            chat.apply_steer_result(entry, outcome)
        }

        // 1. Steer followed by an agent reply + Cancelled -> Confirmed, no error banner.
        let mut replied = Chat {
            core: yi_session::Session::new(Phase::Cancelling),
            entries: vec![
                Entry::Message(RoleInChat::User, None, "问题1".into(), None),
                Entry::Message(
                    RoleInChat::User,
                    None,
                    "改".into(),
                    Some(MessageDetails {
                        steer: Some(SteerStatus::Pending),
                        ..Default::default()
                    }),
                ),
                Entry::Message(RoleInChat::Agent, None, "已修改并验证通过".into(), None),
            ],
            ..Chat::default()
        };
        let msg_id = Uuid::new_v4();
        replied.core.replies.start(msg_id, Some(1));
        assert!(deliver(&mut replied, 1, "本轮已取消").is_none());
        assert!(matches!(
            &replied.entries[1],
            Entry::Message(RoleInChat::User, _, _, Some(d))
                if d.steer == Some(SteerStatus::Confirmed)
        ));

        // 2. Steer confirmed early via transcript USER_INPUT, then turn cancelled before reply -> stays Confirmed, no error.
        let mut early = Chat {
            entries: vec![Entry::Message(
                RoleInChat::User,
                None,
                "改".into(),
                Some(MessageDetails {
                    steer: Some(SteerStatus::Pending),
                    ..Default::default()
                }),
            )],
            ..Chat::default()
        };
        assert!(early.confirm_steer_early(0).is_some());
        assert!(deliver(&mut early, 0, "本轮已取消").is_none());
        assert!(matches!(
            &early.entries[0],
            Entry::Message(RoleInChat::User, _, _, Some(d))
                if d.steer == Some(SteerStatus::Confirmed)
        ));

        // 3. Steer cancelled before any agent reply or early confirmation -> Unconfirmed bubble, but NO red error banner.
        let mut unanswered = Chat {
            core: yi_session::Session::new(Phase::Cancelling),
            entries: vec![Entry::Message(
                RoleInChat::User,
                None,
                "改".into(),
                Some(MessageDetails {
                    steer: Some(SteerStatus::Pending),
                    ..Default::default()
                }),
            )],
            ..Chat::default()
        };
        assert!(deliver(&mut unanswered, 0, "本轮已取消").is_none());
        assert!(matches!(
            &unanswered.entries[0],
            Entry::Message(RoleInChat::User, _, _, Some(d))
                if d.steer == Some(SteerStatus::Unconfirmed)
        ));

        // 4. Genuine runtime rejection (e.g. OpenCode -32603) -> Unconfirmed + red error banner.
        let mut rejected = Chat {
            core: yi_session::Session::new(Phase::Prompting),
            entries: vec![Entry::Message(
                RoleInChat::User,
                None,
                "插话".into(),
                Some(MessageDetails {
                    steer: Some(SteerStatus::Pending),
                    ..Default::default()
                }),
            )],
            ..Chat::default()
        };
        let err = deliver(&mut rejected, 0, "OpenCode 插话失败 (错误码 -32603)");
        assert_eq!(
            err.as_deref(),
            Some("Steer unconfirmed · OpenCode 插话失败 (错误码 -32603)")
        );
        assert!(matches!(
            &rejected.entries[0],
            Entry::Message(RoleInChat::User, _, _, Some(d))
                if d.steer == Some(SteerStatus::Unconfirmed)
        ));
    }

    #[gpui::test]
    fn opencode_ctrl_enter_queues_instead_of_steering_unless_extension_supported(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{ActiveTurn, Entry, Phase, RoleInChat, Workspace};
        use crate::{acp, ui::settings::SendKey};
        use gpui::Focusable;
        use std::time::Instant;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::OpenCodeChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        store.commit_draft(&slug, None).unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (core, inbox) = test_session();
        let queues = store.open_message_queues().unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = Some(root.path().to_path_buf());
            workspace.settings.general.send_key = SendKey::Enter;
            workspace.chats.queues = Ok(queues);
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.core = core;
            chat.core.phase = Phase::Prompting;
            chat.entries = vec![Entry::Message(
                RoleInChat::User,
                None,
                "初始问题".into(),
                None,
            )];
            chat.active_turn = Some(ActiveTurn {
                first_entry: 1,
                started_at: Instant::now(),
                finished: None,
            });
            workspace.chats.input.focus_handle(cx).focus(w, cx);
            workspace
        });
        cx.update(|w, cx| w.draw(cx).clear(cx));

        // Default OpenCode (no _session/steering extension): Ctrl+Enter queues cleanly instead of steering.
        cx.simulate_input("补充一条说明");
        cx.simulate_keystrokes("ctrl-enter");
        assert!(inbox.try_recv_input().is_none());
        let generation = workspace.read_with(cx, |ws, _| {
            assert!(!ws.chats.tasks[&slug].can_steer(Agent::OpenCodeChat));
            let q = ws.chats.queues.as_ref().unwrap().get(&slug).unwrap();
            assert_eq!(q.len(), 1);
            assert_eq!(q[0].text.trim(), "补充一条说明");
            ws.chats.tasks[&slug].generation
        });

        // Once the runtime advertises _session/steering support, Ctrl+Enter steers normally.
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.chat_event(
                    &slug,
                    generation,
                    acp::Event::SteeringSupported(true),
                    w,
                    cx,
                );
            });
        });
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.tasks[&slug].can_steer(Agent::OpenCodeChat));
        });
        cx.simulate_keystrokes("ctrl-enter");
        assert!(matches!(
            inbox.try_recv_input(),
            Some(acp::Input::Steer { text, .. }) if text.trim() == "补充一条说明"
        ));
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
            chat.core.phase = Phase::Idle;
            chat.message(RoleInChat::User, None, "查找测试".into());
            chat.message(
                RoleInChat::Agent,
                None,
                format!(
                    "{}\n\n**查找测试**{}查找测试",
                    "这是一段填充内容。\n\n".repeat(350),
                    "第二段。\n\n".repeat(200)
                ),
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
            assert_eq!(ws.chats.search.total(), 3);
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
        let first_offset = workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.chats.search_match_state(1), Some(true));
            let top = ws.chats.tasks[&slug].transcript.list.logical_scroll_top();
            assert_eq!(top.item_ix, 1);
            assert!(top.offset_in_item > px(1000.), "匹配文字应滚入视口");
            top.offset_in_item
        });
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.click(Click::Chat(ChatAction::SearchStep(1)), w, cx);
                assert_eq!(ws.chats.search_match_state(1), Some(true));
                assert_eq!(ws.chats.search.cursor, 2);
                assert!(ws.chats.search.pending.is_none());
            });
        });
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                let top = ws.chats.tasks[&slug].transcript.list.logical_scroll_top();
                assert!(top.offset_in_item > first_offset);
                let chat = ws.chats.tasks.get_mut(&slug).unwrap();
                chat.message(RoleInChat::Agent, None, " 追加查找测试".into());
                ws.update_chat_search(0, cx);
                assert!(ws.chats.search.pending.is_some());
                ws.click(Click::Chat(ChatAction::SearchStep(1)), w, cx);
                assert_eq!(ws.chats.search_match_state(0), Some(true));
                ws.click(Click::Chat(ChatAction::SearchStep(-1)), w, cx);
                assert_eq!(ws.chats.search_match_state(1), Some(true));
            });
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                assert_eq!(ws.chats.search.total(), 4);
                for query in ["查找", "追加"] {
                    ws.chats
                        .search_input
                        .update(cx, |input, cx| input.set_value(query, w, cx));
                    ws.update_chat_search(0, cx);
                }
            });
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                assert_eq!(ws.chats.search.total(), 1);
                ws.close_chat_search(w, cx);
                assert_eq!(ws.chats.search.total(), 0);
                ws.open_chat_search(w, cx);
            });
        });
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| assert_eq!(ws.chats.search.total(), 1));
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
            workspace
                .chats
                .tasks
                .entry(slug.clone())
                .or_default()
                .core
                .phase = Phase::Idle;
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
    fn codex_no_arg_slash_command_popup_closes_and_submits_on_enter(cx: &mut gpui::TestAppContext) {
        use super::{AvailableCommand, Phase, Workspace};
        use crate::{acp, ui::settings::SendKey};
        use gpui::Focusable;
        use std::path::Path;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::CodexChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        store.commit_draft(&slug, None).unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (core, inbox) = test_session();
        let mut compact_meta = serde_json::Map::new();
        compact_meta.insert("kind".into(), serde_json::Value::String("command".into()));
        let mut skill_meta = serde_json::Map::new();
        skill_meta.insert("kind".into(), serde_json::Value::String("skill".into()));
        let available_commands = vec![
            AvailableCommand::new("compact", "压缩当前 Codex 会话上下文以释放窗口空间")
                .meta(compact_meta),
            AvailableCommand::new("codeany", "Control macOS desktop apps").meta(skill_meta),
        ];

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(Path::to_path_buf);
            workspace.settings.general.send_key = SendKey::Enter;
            workspace.chats.set_send_key(SendKey::Enter, w, cx);
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.core = core;
            chat.core.phase = Phase::Idle;
            chat.available_commands = available_commands;
            workspace
        });

        cx.update(|w, cx| {
            let input = workspace.read(cx).chats.input.clone();
            input.focus_handle(cx).focus(w, cx);
        });
        cx.run_until_parked();

        workspace.update(cx, |ws, _| {
            ws.ui_state_dir = root.path().to_owned();
            yi_engine::skills::create(
                &ws.ui_state_dir,
                "---\nname: briefing\ndescription: 生成每日简报\n---\n\n生成简报",
            )
            .unwrap();
        });
        cx.simulate_input("/简报");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert_eq!(ws.chats.input.read(cx).value(), "[skill:briefing] ");
            assert!(!ws.chats.popup.is_open());
        });
        assert!(inbox.try_recv_input().is_none());
        cx.update(|w, cx| {
            let input = workspace.read(cx).chats.input.clone();
            input.update(cx, |s, cx| s.set_value("", w, cx));
        });
        cx.run_until_parked();

        // 1. Typing `/` and confirming `/compact` closes the popup without reopening it.
        cx.simulate_input("/");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.popup.is_open(), "popup should open on `/`");
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert!(
                !ws.chats.popup.is_open(),
                "confirming `/compact` must keep popup closed instead of reopening"
            );
            assert_eq!(ws.chats.input.read(cx).value(), "/compact");
        });
        assert!(
            inbox.try_recv_input().is_none(),
            "first enter only completes `/` -> `/compact`"
        );

        // Second enter now sends `/compact`.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let sent_text = match inbox.try_recv_input() {
            Some(acp::Input::Prompt(text, _)) => Some(text),
            _ => None,
        };
        assert_eq!(
            sent_text.as_deref().map(str::trim),
            Some("/compact"),
            "second enter should send `/compact`"
        );

        // Reset chat to Idle for the next checks.
        workspace.update(cx, |ws, _| {
            ws.chats.tasks.get_mut(&slug).unwrap().core.phase = Phase::Idle;
        });

        // 2. Typing `/compact` directly and pressing Enter sends immediately in Enter mode.
        cx.simulate_input("/compact");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(
                ws.chats.popup.is_open(),
                "popup opens while typing `/compact`"
            );
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert!(!ws.chats.popup.is_open(), "popup should close on submit");
            assert_eq!(ws.chats.input.read(cx).value(), "");
        });
        assert!(matches!(
            inbox.try_recv_input(),
            Some(acp::Input::Prompt(ref text, _)) if text.trim() == "/compact"
        ));

        // Reset chat to Idle.
        workspace.update(cx, |ws, _| {
            ws.chats.tasks.get_mut(&slug).unwrap().core.phase = Phase::Idle;
        });

        // 3. Typing `/compact` and pressing Tab dismisses popup without sending.
        cx.simulate_input("/compact");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.popup.is_open());
        });
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert!(!ws.chats.popup.is_open(), "`tab` should dismiss popup");
            assert_eq!(ws.chats.input.read(cx).value(), "/compact");
        });
        assert!(inbox.try_recv_input().is_none());

        // 4. In ControlEnter mode: Enter dismisses without newline, Ctrl+Enter sends directly.
        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.settings.general.send_key = SendKey::ControlEnter;
                ws.chats.set_send_key(SendKey::ControlEnter, w, cx);
            });
            let input = workspace.read(cx).chats.input.clone();
            input.update(cx, |s, cx| s.set_value("", w, cx));
        });
        cx.run_until_parked();

        cx.simulate_input("/compact");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert!(!ws.chats.popup.is_open());
            assert_eq!(
                ws.chats.input.read(cx).value(),
                "/compact",
                "Enter in ControlEnter mode must dismiss popup without inserting a newline"
            );
        });
        assert!(inbox.try_recv_input().is_none());

        cx.update(|w, cx| {
            let input = workspace.read(cx).chats.input.clone();
            input.update(cx, |s, cx| s.set_value("", w, cx));
        });
        cx.run_until_parked();
        cx.simulate_input("/compact");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.popup.is_open());
        });
        cx.simulate_keystrokes("ctrl-enter");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            assert!(!ws.chats.popup.is_open());
            assert_eq!(ws.chats.input.read(cx).value(), "");
        });
        assert!(matches!(
            inbox.try_recv_input(),
            Some(acp::Input::Prompt(ref text, _)) if text.trim() == "/compact"
        ));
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
            chat.core.phase = Phase::Idle;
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
            chat.core.phase = Phase::Prompting;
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

        let (following_at_bottom, viewport_after, last_bounds) =
            workspace.read_with(cx, |ws, _| {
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

        let (core, inbox) = test_session();
        let queues = store.open_message_queues().unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(Path::to_path_buf);
            workspace.chats.queues = Ok(queues);
            let chat = workspace.chats.tasks.entry(slug.clone()).or_default();
            chat.core = core;
            chat.core.phase = Phase::Prompting;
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
            core: yi_session::Session::new(Phase::Idle),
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
        assert_eq!(chat.core.phase, Phase::Idle);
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
        assert_eq!(switching.label, "Switching to Codex…");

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
        assert_eq!(connecting.label, "Connecting to Codex…");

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
        assert_eq!(loading_cfg.label, "Loading Pi models…");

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
        assert_eq!(locked_offline.label, "Connect to select model");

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
            ws.chats.tasks.entry(slug.clone()).or_default().core.phase = Phase::Idle;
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
                ws.chats.tasks.entry(slug.clone()).or_default().core.phase = Phase::Connecting;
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
                ws.chats.tasks.entry(slug.clone()).or_default().core.phase = Phase::Idle;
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
    fn hovering_model_popover_choice_shows_full_name_tooltip(cx: &mut gpui::TestAppContext) {
        use super::{
            Phase, SelectConfig, SessionConfigOptionCategory, SessionConfigSelectOption, Workspace,
        };

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::OpenCodeChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (workspace, cx) = cx.add_window_view(|window, cx| {
            let mut ws = Workspace::new(unavailable_dir, window, cx);
            ws.error = None;
            ws.view.library = store.library.clone();
            ws.view.work_dir = store.library.directory().map(std::path::Path::to_path_buf);
            let chat = ws.chats.tasks.entry(slug.clone()).or_default();
            chat.core.phase = Phase::Idle;
            chat.models = Some(std::sync::Arc::new(SelectConfig {
                id: "model".into(),
                category: SessionConfigOptionCategory::Model,
                current: "opencode/deepseek-v4.1-flash-free".into(),
                choices: vec![SessionConfigSelectOption::new(
                    "opencode/deepseek-v4.1-flash-free",
                    "OpenCode API / DeepSeek V4.1 Flash Free Very Long Name",
                )],
            }));
            ws
        });
        let _ = &workspace;
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let trigger = cx
            .debug_bounds("chat-model-trigger")
            .expect("model selector trigger should be painted");
        cx.simulate_click(trigger.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let choice_bounds = cx
            .debug_bounds("model-popover-choice-0")
            .expect("model choice row should be painted inside popover");
        cx.simulate_mouse_move(choice_bounds.center(), None, Default::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-choice-tooltip").is_some(),
            "hovering a truncated model choice in the popover should display its full-name tooltip"
        );
    }

    #[test]
    fn model_matches_query_supports_multi_term_name_and_id_filtering() {
        use super::model_matches_query;

        assert!(model_matches_query(
            "OpenCode API / DeepSeek V4.1 Flash",
            "opencode/deepseek-v4.1-flash",
            "  "
        ));
        assert!(model_matches_query(
            "OpenCode API / DeepSeek V4.1 Flash",
            "opencode/deepseek-v4.1-flash",
            "deepseek flash"
        ));
        assert!(model_matches_query(
            "OpenCode API / MiMo-V2.6-Flash Free",
            "xiaomi/mimo-v2.6-flash-free",
            "xiaomi free"
        ));
        assert!(!model_matches_query(
            "OpenCode API / Big Pickle",
            "opencode/big-pickle",
            "deepseek"
        ));
    }

    #[gpui::test]
    fn model_popover_filters_by_search_and_shows_icon_only_provider_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{
            Phase, SelectConfig, SessionConfigOptionCategory, SessionConfigSelectOption, Workspace,
        };

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::OpenCodeChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (workspace, cx) = cx.add_window_view(|window, cx| {
            let mut ws = Workspace::new(unavailable_dir, window, cx);
            ws.error = None;
            ws.view.library = store.library.clone();
            ws.view.work_dir = store.library.directory().map(std::path::Path::to_path_buf);
            let chat = ws.chats.tasks.entry(slug.clone()).or_default();
            chat.core.phase = Phase::Idle;
            chat.models = Some(std::sync::Arc::new(SelectConfig {
                id: "model".into(),
                category: SessionConfigOptionCategory::Model,
                current: "opencode/deepseek-v4-pro".into(),
                choices: vec![
                    SessionConfigSelectOption::new(
                        "opencode/deepseek-v4-pro",
                        "DeepSeek / DeepSeek V4 Pro",
                    ),
                    SessionConfigSelectOption::new(
                        "opencode/mimo-v2.6-flash",
                        "OpenCode API / MiMo-V2.6-Flash",
                    ),
                    SessionConfigSelectOption::new(
                        "opencode/big-pickle",
                        "OpenCode API / Big Pickle",
                    ),
                ],
            }));
            ws
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let trigger = cx
            .debug_bounds("chat-model-trigger")
            .expect("model selector trigger should be painted");
        cx.simulate_click(trigger.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        // Provider tab is a compact icon-only tab (~32px wide) and shows agent name on hover.
        let tab_bounds = cx
            .debug_bounds("model-popover-provider-2")
            .expect("OpenCode provider tab should be painted");
        assert!(
            f32::from(tab_bounds.size.width) <= 36.0,
            "provider tab should be compact icon-only, got width {:?}",
            tab_bounds.size.width
        );
        cx.simulate_mouse_move(tab_bounds.center(), None, Default::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-provider-tab-tooltip").is_some(),
            "hovering an icon-only provider tab should display its name tooltip"
        );

        // Search bar and all 3 choices are initially visible.
        assert!(cx.debug_bounds("model-popover-search").is_some());
        assert!(cx.debug_bounds("model-popover-choice-0").is_some());
        assert!(cx.debug_bounds("model-popover-choice-1").is_some());
        assert!(cx.debug_bounds("model-popover-choice-2").is_some());

        // Typing a query filters the model list live inside the open popover.
        cx.update(|window, cx| {
            let input = workspace.read(cx).chats.model_search_input.clone();
            input.update(cx, |input, cx| input.set_value("mimo flash", window, cx));
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(cx.debug_bounds("model-popover-choice-0").is_none());
        assert!(cx.debug_bounds("model-popover-choice-1").is_some());
        assert!(cx.debug_bounds("model-popover-choice-2").is_none());

        // Non-matching query displays the empty search state.
        cx.update(|window, cx| {
            let input = workspace.read(cx).chats.model_search_input.clone();
            input.update(cx, |input, cx| {
                input.set_value("no-such-model-xyz", window, cx)
            });
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(cx.debug_bounds("model-popover-search-empty").is_some());

        // Dismissing the popover clears the search query automatically.
        cx.simulate_keystrokes("escape");
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        workspace.read_with(cx, |ws, cx| {
            assert!(
                ws.chats.model_search_input.read(cx).value().is_empty(),
                "closing the model popover should reset the model search input"
            );
        });
    }

    #[gpui::test]
    fn model_popover_embeds_thought_and_speed_controls_and_stays_open_on_toggle(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{
            Phase, SelectConfig, SessionConfigOptionCategory, SessionConfigSelectOption, Workspace,
        };
        use std::sync::Arc;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::CodexChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (core, inbox, _ack) = yi_session::Session::connected(Uuid::new_v4());
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            let mut ws = Workspace::new(unavailable_dir, window, cx);
            ws.view.library = store.library.clone();
            ws.view.work_dir = Some(root.path().to_path_buf());
            let chat = ws.chats.tasks.entry(slug.clone()).or_default();
            chat.core = core;
            chat.core.phase = Phase::Idle;
            chat.models = Some(Arc::new(SelectConfig {
                id: "model".into(),
                category: SessionConfigOptionCategory::Model,
                current: "gpt-6.3-astra".into(),
                choices: vec![
                    SessionConfigSelectOption::new("gpt-6.3-astra", "GPT-6.3 Astra"),
                    SessionConfigSelectOption::new("gpt-6.4-nova", "GPT-6.4 Nova"),
                ],
            }));
            chat.thoughts = Some(Arc::new(SelectConfig {
                id: "reasoning_effort".into(),
                category: SessionConfigOptionCategory::ThoughtLevel,
                current: "high".into(),
                choices: vec![
                    SessionConfigSelectOption::new("low", "低"),
                    SessionConfigSelectOption::new("medium", "中"),
                    SessionConfigSelectOption::new("high", "高"),
                ],
            }));
            chat.speeds = Some(Arc::new(SelectConfig {
                id: "speed".into(),
                category: SessionConfigOptionCategory::Other("speed".into()),
                current: "default".into(),
                choices: vec![
                    SessionConfigSelectOption::new("default", "标准"),
                    SessionConfigSelectOption::new("fast", "快速"),
                ],
            }));
            ws
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let trigger = cx
            .debug_bounds("chat-model-trigger")
            .expect("unified model trigger should be painted");
        cx.simulate_click(trigger.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        assert!(cx.debug_bounds("model-popover-content").is_some());
        assert!(cx.debug_bounds("model-popover-reasoning-footer").is_some());
        assert!(cx.debug_bounds("model-popover-thoughts").is_some());
        assert!(cx.debug_bounds("model-popover-speeds").is_some());

        // Clicking a model choice sends SetConfig and keeps the popover open so reasoning options can still be adjusted.
        let model_opt = cx
            .debug_bounds("model-popover-choice-1")
            .expect("second model choice should be painted");
        cx.simulate_click(model_opt.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-popover-content").is_some(),
            "selecting a model should keep model popover open for reasoning adjustments"
        );
        let req = inbox.try_recv().expect("model SetConfig should be sent");
        assert!(matches!(
            req,
            yi_session::worker::Request::Send(
                crate::acp::Input::SetConfig(id, val, SessionConfigOptionCategory::Model),
                _,
            ) if id.0.as_ref() == "model" && val.0.as_ref() == "gpt-6.4-nova"
        ));
        workspace.update(cx, |ws, cx| {
            let chat = ws.chats.tasks.get_mut(&slug).unwrap();
            chat.core.phase = Phase::Idle;
            cx.notify();
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        // Clicking a thought level sends SetConfig and keeps the popover open.
        let thought_opt = cx
            .debug_bounds("model-popover-thought-0")
            .expect("thought option should be painted");
        cx.simulate_click(thought_opt.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-popover-content").is_some(),
            "selecting thought effort should keep model popover open"
        );
        let req = inbox.try_recv().expect("thought SetConfig should be sent");
        assert!(matches!(
            req,
            yi_session::worker::Request::Send(
                crate::acp::Input::SetConfig(id, val, SessionConfigOptionCategory::ThoughtLevel),
                _,
            ) if id.0.as_ref() == "reasoning_effort" && val.0.as_ref() == "low"
        ));

        // Simulate backend acknowledging the thought update, then toggle speed mode.
        workspace.update(cx, |ws, cx| {
            let chat = ws.chats.tasks.get_mut(&slug).unwrap();
            chat.core.phase = Phase::Idle;
            cx.notify();
        });
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let speed_opt = cx
            .debug_bounds("model-popover-speed-1")
            .expect("speed option should be painted");
        cx.simulate_click(speed_opt.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("model-popover-content").is_some(),
            "toggling speed mode should keep model popover open"
        );
        let req = inbox.try_recv().expect("speed SetConfig should be sent");
        assert!(matches!(
            req,
            yi_session::worker::Request::Send(
                crate::acp::Input::SetConfig(id, val, SessionConfigOptionCategory::Other(ref cat)),
                _,
            ) if id.0.as_ref() == "speed" && val.0.as_ref() == "fast" && cat == "speed"
        ));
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

            let mut main_chat = Chat {
                core: yi_session::Session::new(Phase::Idle),
                ..Chat::default()
            };
            main_chat.message(RoleInChat::User, None, "你好".into());
            main_chat.transcript.sync(&main_chat.entries, false);
            ws.chats.tasks.insert("main-chat".into(), main_chat);

            let mut side_chat = Chat {
                core: yi_session::Session::new(Phase::Idle),
                ..Chat::default()
            };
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

        let main_transcript = cx
            .debug_bounds("acp-transcript")
            .expect("main transcript bounds");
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
            f32::from(main_transcript.bottom()) <= f32::from(main_composer.top()) + 1.0,
            "transcript viewport should stop cleanly above the floating composer without extending behind it: transcript={:?}, composer={:?}",
            main_transcript,
            main_composer
        );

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

    #[test]
    fn turn_status_reports_compaction_and_slash_commands() {
        use super::{ActiveTurn, Chat, Entry, Phase, RoleInChat};
        use crate::acp;
        use agent_client_protocol::v1::schema::{ToolCall, ToolCallId, ToolCallStatus};
        use std::time::Instant;

        let mut chat = Chat {
            core: yi_session::Session::new(Phase::Prompting),
            entries: vec![Entry::Message(
                RoleInChat::User,
                None,
                "/compact ".into(),
                None,
            )],
            ..Chat::default()
        };
        let turn = ActiveTurn {
            first_entry: 1,
            started_at: Instant::now(),
            finished: None,
        };
        assert_eq!(chat.turn_status(&turn), "Compacting context…");

        // Active compaction tool also reports compacting even for non-/compact auto-compaction.
        chat.entries[0] = Entry::Message(RoleInChat::User, None, "继续开发".into(), None);
        let compact_id = ToolCallId::new("cmp-1");
        chat.tool_update(
            ToolCall::new(compact_id, acp::compact_tool_title())
                .status(ToolCallStatus::InProgress)
                .into(),
        );
        assert_eq!(chat.turn_status(&turn), "Compacting context…");

        // Generic slash command reports executing command before thoughts/tools arrive.
        let cmd_chat = Chat {
            core: yi_session::Session::new(Phase::Prompting),
            entries: vec![Entry::Message(
                RoleInChat::User,
                None,
                "/status".into(),
                None,
            )],
            ..Chat::default()
        };
        assert_eq!(cmd_chat.turn_status(&turn), "Running command…");
    }

    #[gpui::test]
    fn silent_compact_and_slash_command_emit_completion_status_on_end_turn(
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
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.view.library = store.library.clone();
            ws.chats.queues = Ok(store.open_message_queues().unwrap());
            ws
        });

        cx.update(|w, cx| {
            workspace.update(cx, |ws, cx| {
                // 1. Silent `/compact` EndTurn emits compaction completion status.
                let mut chat = Chat::default();
                let generation = chat.generation;
                chat.core.phase = Phase::Prompting;
                chat.usage = acp::ContextUsage {
                    context_used: Some(226_926),
                    context_size: Some(1_048_576),
                    ..Default::default()
                };
                chat.entries.push(Entry::Message(
                    RoleInChat::User,
                    None,
                    "/compact".into(),
                    None,
                ));
                chat.active_turn = Some(ActiveTurn {
                    first_entry: 1,
                    started_at: Instant::now(),
                    finished: None,
                });
                ws.chats.tasks.insert(slug.clone(), chat);
                // AGY reports the summarization call's own input+output tokens during `/compact`.
                ws.chat_event(
                    &slug,
                    generation,
                    acp::Event::Update(Box::new(SessionUpdate::UsageUpdate(
                        agent_client_protocol::v1::schema::UsageUpdate::new(232_019, 1_048_576),
                    ))),
                    w,
                    cx,
                );
                assert_eq!(ws.chats.tasks[&slug].usage.context_used, Some(226_926));
                ws.chat_event(
                    &slug,
                    generation,
                    acp::Event::End(StopReason::EndTurn),
                    w,
                    cx,
                );
                let chat = &ws.chats.tasks[&slug];
                assert!(matches!(
                    &chat.entries[..],
                    [
                        Entry::Message(RoleInChat::User, None, u, None),
                        Entry::Message(RoleInChat::Agent, None, a, Some(_)),
                    ] if u == "/compact" && a == acp::COMPACT_COMPLETED_MESSAGE
                ));
                assert_eq!(chat.usage.context_used, None);
                assert_eq!(chat.usage.context_size, Some(1_048_576));
                assert!(chat.usage.pending_compact_refresh);

                // Subsequent normal turn updates context_used and clears pending_compact_refresh.
                let chat = ws.chats.tasks.get_mut(&slug).unwrap();
                let generation = chat.generation;
                chat.core.phase = Phase::Prompting;
                chat.transcript = Transcript::default();
                chat.entries
                    .push(Entry::Message(RoleInChat::User, None, "继续".into(), None));
                chat.active_turn = Some(ActiveTurn {
                    first_entry: chat.entries.len(),
                    started_at: Instant::now(),
                    finished: None,
                });
                ws.chat_event(
                    &slug,
                    generation,
                    acp::Event::Update(Box::new(SessionUpdate::UsageUpdate(
                        agent_client_protocol::v1::schema::UsageUpdate::new(25_985, 1_048_576),
                    ))),
                    w,
                    cx,
                );
                assert_eq!(ws.chats.tasks[&slug].usage.context_used, Some(25_985));
                assert!(!ws.chats.tasks[&slug].usage.pending_compact_refresh);
                ws.chat_event(
                    &slug,
                    generation,
                    acp::Event::End(StopReason::EndTurn),
                    w,
                    cx,
                );

                // 2. When backend already replied to `/compact`, no duplicate message is added.
                let chat = ws.chats.tasks.get_mut(&slug).unwrap();
                let generation = chat.generation;
                chat.entries.clear();
                chat.transcript = Transcript::default();
                chat.core.phase = Phase::Prompting;
                chat.entries.push(Entry::Message(
                    RoleInChat::User,
                    None,
                    "/compact".into(),
                    None,
                ));
                chat.entries.push(Entry::Message(
                    RoleInChat::Agent,
                    None,
                    "Compacted 10 messages.".into(),
                    None,
                ));
                chat.active_turn = Some(ActiveTurn {
                    first_entry: 1,
                    started_at: Instant::now(),
                    finished: None,
                });
                ws.chat_event(
                    &slug,
                    generation,
                    acp::Event::End(StopReason::EndTurn),
                    w,
                    cx,
                );
                assert_eq!(ws.chats.tasks[&slug].entries.len(), 2);

                // 3. Silent generic slash command emits generic completion status.
                let chat = ws.chats.tasks.get_mut(&slug).unwrap();
                let generation = chat.generation;
                chat.entries.clear();
                chat.core.phase = Phase::Prompting;
                chat.entries.push(Entry::Message(
                    RoleInChat::User,
                    None,
                    "/status".into(),
                    None,
                ));
                chat.active_turn = Some(ActiveTurn {
                    first_entry: 1,
                    started_at: Instant::now(),
                    finished: None,
                });
                ws.chat_event(
                    &slug,
                    generation,
                    acp::Event::End(StopReason::EndTurn),
                    w,
                    cx,
                );
                assert!(matches!(
                    &ws.chats.tasks[&slug].entries[..],
                    [
                        Entry::Message(RoleInChat::User, None, u, None),
                        Entry::Message(RoleInChat::Agent, None, a, Some(_)),
                    ] if u == "/status" && a == "Command `/status` completed."
                ));
            });
        });
    }

    #[test]
    fn chat_event_slice_yield_and_subagent_query_filter() {
        use super::{
            CHAT_EVENT_SLICE_BUDGET, CHAT_EVENT_SLICE_MAX, Chat, Entry, Tool,
            should_yield_chat_event_slice,
        };
        use agent_client_protocol::v1::schema::ToolCallId;
        use std::time::Duration;

        assert!(!should_yield_chat_event_slice(1, Duration::from_millis(1)));
        assert!(should_yield_chat_event_slice(
            CHAT_EVENT_SLICE_MAX,
            Duration::from_millis(0)
        ));
        assert!(should_yield_chat_event_slice(1, CHAT_EVENT_SLICE_BUDGET));

        // Ordinary non-subagent tools should produce zero queries without
        // populating the seen set or triggering subagent polling.
        let mut chat = Chat::default();
        let tool_id = ToolCallId::new("tool-read-1");
        chat.entries.push(Entry::Tools {
            ids: vec![tool_id.clone()],
        });
        chat.tools.insert(
            tool_id,
            Tool {
                title: "读取文件".into(),
                name: Some("read_file".into()),
                ..Tool::default()
            },
        );
        assert!(chat.antigravity_invoke_queries().is_empty());

        let invoke_id = ToolCallId::new("tool-sub-1");
        chat.entries.push(Entry::Tools {
            ids: vec![invoke_id.clone()],
        });
        chat.tools.insert(
            invoke_id.clone(),
            Tool {
                title: "Run invoke_subagent".into(),
                name: Some("invoke_subagent".into()),
                input: Some(serde_json::json!({
                    "Role": "Researcher",
                    "TypeName": "research",
                    "Prompt": "inspect"
                })),
                ..Tool::default()
            },
        );
        let queries = chat.antigravity_invoke_queries();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].tool_id, invoke_id);
    }

    #[gpui::test]
    fn question_panel_spacing_and_focus_ring_clearance(cx: &mut gpui::TestAppContext) {
        use super::{Chat, Phase, RoleInChat, Workspace, questions};
        use crate::question::{ChoiceOption, FieldKind, OtherOption, Question, QuestionField};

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
        let library = store.library.clone();
        let work_dir = library.directory().map(std::path::Path::to_path_buf);
        let unavailable_dir = temp.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let question = Question {
            source: "示例提问".into(),
            message: "请选择方案".into(),
            fields: vec![
                QuestionField {
                    id: "q1".into(),
                    label: "入口处理方式".into(),
                    description: None,
                    required: true,
                    kind: FieldKind::Choice {
                        options: vec![
                            ChoiceOption {
                                value: "a".into(),
                                label: "方案 A：隐藏内置入口".into(),
                                description: Some("仅保留通用路径".into()),
                            },
                            ChoiceOption {
                                value: "b".into(),
                                label: "方案 B：保留内置入口并重命名".into(),
                                description: None,
                            },
                            ChoiceOption {
                                value: "c".into(),
                                label: "方案 C：按配置开关控制".into(),
                                description: None,
                            },
                            ChoiceOption {
                                value: "d".into(),
                                label: "方案 D：迁移到设置页".into(),
                                description: None,
                            },
                        ],
                        multiple: false,
                        other: Some(OtherOption {
                            field_id: None,
                            label: "其他".into(),
                            description: Some("自定义输入".into()),
                            secret: false,
                            default: "自定义方案".into(),
                            min: None,
                            max: None,
                        }),
                        default: Vec::new(),
                        min: None,
                        max: None,
                    },
                },
                QuestionField {
                    id: "q2".into(),
                    label: "第二题".into(),
                    description: None,
                    required: false,
                    kind: FieldKind::Toggle { default: None },
                },
            ],
        };

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.view.library = library;
            ws.view.work_dir = work_dir;

            let mut chat = Chat {
                core: yi_session::Session::new(Phase::Prompting),
                ..Chat::default()
            };
            chat.message(RoleInChat::User, None, "帮我确认一下方案".into());
            chat.message(RoleInChat::Agent, None, "好的，有几个问题需要确认。".into());
            chat.transcript.sync(&chat.entries, false);
            let token = Uuid::new_v4();
            let question = chat.core.ask(token, question).unwrap();
            let mut card = questions::QuestionCard::new(token, question, w, cx);
            card.select(0, 4, w, cx);
            chat.question_cards.insert(token, card);
            ws.chats.tasks.insert("main-chat".into(), chat);
            ws
        });
        let _ = &workspace;

        for _ in 0..6 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let viewport = cx
            .debug_bounds("question-body-viewport")
            .expect("question body viewport bounds");
        let other_option = cx
            .debug_bounds("question-other-option")
            .expect("question other option bounds");
        let custom_input = cx
            .debug_bounds("question-custom-input")
            .expect("question custom input bounds");
        let panel_slot = cx
            .debug_bounds("question-panel-slot")
            .expect("question panel slot bounds");
        let transcript_vp = cx
            .debug_bounds("acp-transcript")
            .expect("chat transcript viewport bounds");

        // 1. Custom input has breathing room below the "其他" option card.
        let gap_above_input = f32::from(custom_input.top()) - f32::from(other_option.bottom());
        assert!(
            gap_above_input >= 9.0,
            "custom input should be separated from the '其他' option, got gap={gap_above_input:.1}px"
        );

        // 2. Focus ring (3px outward) is not clipped on left, right, or bottom of the scroll viewport.
        let left_clearance = f32::from(custom_input.left()) - f32::from(viewport.left());
        let right_clearance = f32::from(viewport.right()) - f32::from(custom_input.right());
        let bottom_clearance = f32::from(viewport.bottom()) - f32::from(custom_input.bottom());
        assert!(
            left_clearance >= 6.0 && right_clearance >= 6.0 && bottom_clearance >= 6.0,
            "custom input focus ring needs >=6px clearance inside scroll viewport, got left={left_clearance:.1}px right={right_clearance:.1}px bottom={bottom_clearance:.1}px"
        );

        // 3. Popped-up question panel leaves clear top separation below the chat transcript.
        let gap_above_panel = f32::from(panel_slot.top()) - f32::from(transcript_vp.bottom());
        assert!(
            gap_above_panel >= 14.0,
            "question panel should have top breathing room below chat transcript, got gap={gap_above_panel:.1}px (transcript={transcript_vp:?}, panel={panel_slot:?})"
        );

        // 4. Composer textarea wrapper offsets built-in horizontal editor padding (`input_px`)
        //    so text aligns symmetrically with the composer's inner padding (attachments & toolbar).
        let composer = cx
            .debug_bounds("chat-composer")
            .expect("chat composer bounds");
        let input_wrap = cx
            .debug_bounds("chat-composer-input-wrap")
            .expect("chat composer input wrapper bounds");
        let inset = f32::from(gpui::component::Size::Medium.input_px());
        let text_left = f32::from(input_wrap.left()) + inset;
        let text_right = f32::from(input_wrap.right()) - inset;
        let expected_left = f32::from(composer.left()) + 15.0; // 1px border + 14px px_3p5
        let expected_right = f32::from(composer.right()) - 15.0;
        assert!(
            (text_left - expected_left).abs() <= 1.0 && (text_right - expected_right).abs() <= 1.0,
            "composer text edges should align with px_3p5 inner column: text=({text_left:.1}..{text_right:.1}), expected=({expected_left:.1}..{expected_right:.1}), composer={composer:?}, wrap={input_wrap:?}"
        );
    }

    #[gpui::test]
    fn ctrl_j_jumps_to_next_pending_session(cx: &mut gpui::TestAppContext) {
        use super::{Chat, Phase, Workspace};
        use crate::workspace::Command;
        use gpui::Focusable as _;

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut store = Store::open(data).unwrap();
        store
            .create_session(
                "scratch",
                "first-chat".into(),
                "第一会话".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )
            .unwrap();
        store
            .create_session(
                "scratch",
                "second-chat".into(),
                "第二会话".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )
            .unwrap();
        let library = store.library.clone();
        let work_dir = library.directory().map(std::path::Path::to_path_buf);
        let unavailable_dir = temp.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.tx = Some(cmd_tx);
            ws.view.library = library;
            ws.view.work_dir = work_dir;

            let first = Chat {
                core: yi_session::Session::new(Phase::Idle),
                unread_completed_at: Some(chrono::Local::now()),
                ..Chat::default()
            };
            ws.chats.tasks.insert("first-chat".into(), first);

            let second = Chat {
                core: yi_session::Session::new(Phase::Idle),
                ..Chat::default()
            };
            ws.chats.tasks.insert("second-chat".into(), second);

            ws.panels.expanded = true;
            ws.chats.input.focus_handle(cx).focus(w, cx);
            ws
        });

        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        cx.simulate_keystrokes("ctrl-j");
        cx.run_until_parked();

        assert!(
            matches!(
                cmd_rx.try_recv(),
                Ok(Command::SelectSession(ref slug)) if slug == "first-chat"
            ),
            "Ctrl+J should jump to the next pending session"
        );
        workspace.read_with(cx, |ws, _| {
            assert!(
                !ws.panels.expanded,
                "Ctrl+J should exit right-panel full-width expansion when jumping to a session"
            );
        });
    }

    #[gpui::test]
    fn clicking_task_plan_card_edges_and_buttons_toggles_cleanly(cx: &mut gpui::TestAppContext) {
        use super::{Chat, Phase, RoleInChat, Workspace};
        use agent_client_protocol::v1::schema::{
            Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, SessionUpdate,
        };
        use gpui::{point, px};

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

            let mut chat = Chat {
                core: yi_session::Session::new(Phase::Idle),
                ..Chat::default()
            };
            chat.message(RoleInChat::User, None, "执行任务计划".into());
            chat.update(SessionUpdate::Plan(Plan::new(vec![
                PlanEntry::new(
                    "第一步",
                    PlanEntryPriority::Medium,
                    PlanEntryStatus::Completed,
                ),
                PlanEntry::new(
                    "第二步",
                    PlanEntryPriority::Medium,
                    PlanEntryStatus::Completed,
                ),
            ])));
            chat.sync_transcript();
            ws.chats.tasks.insert("main-chat".into(), chat);
            ws
        });

        let draw = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..3 {
                cx.run_until_parked();
                cx.update(|w, cx| w.draw(cx).clear(cx));
            }
        };
        draw(cx);

        // Completed plan starts collapsed.
        workspace.read_with(cx, |ws, _| {
            assert!(!ws.chats.tasks["main-chat"].plan.is_expanded());
        });

        // 1. Clicking near the top-left edge (3px inside border) expands the plan.
        let card = cx
            .debug_bounds("task-plan-card")
            .expect("task plan card bounds");
        cx.simulate_click(
            point(card.left() + px(3.), card.top() + px(3.)),
            Default::default(),
        );
        draw(cx);
        workspace.read_with(cx, |ws, _| {
            assert!(
                ws.chats.tasks["main-chat"].plan.is_expanded(),
                "clicking near top-left edge of collapsed plan card should expand it"
            );
        });

        // 2. Clicking the chevron button collapses cleanly (does NOT double-toggle).
        let chevron = cx
            .debug_bounds("plan-chevron-btn")
            .expect("plan chevron button bounds");
        cx.simulate_click(chevron.center(), Default::default());
        draw(cx);
        workspace.read_with(cx, |ws, _| {
            assert!(
                !ws.chats.tasks["main-chat"].plan.is_expanded(),
                "clicking chevron button should collapse without double-toggling"
            );
        });

        // 3. Clicking near the bottom-left edge (3px inside border) of collapsed card expands it.
        let card = cx
            .debug_bounds("task-plan-card")
            .expect("task plan card bounds");
        cx.simulate_click(
            point(card.left() + px(3.), card.bottom() - px(3.)),
            Default::default(),
        );
        draw(cx);
        workspace.read_with(cx, |ws, _| {
            assert!(
                ws.chats.tasks["main-chat"].plan.is_expanded(),
                "clicking near bottom-left edge of collapsed plan card should expand it"
            );
        });

        // 4. Clicking near the right edge padding of header collapses it.
        let toggle = cx
            .debug_bounds("plan-toggle-area")
            .expect("plan toggle area bounds");
        cx.simulate_click(
            point(toggle.right() - px(3.), toggle.top() + px(3.)),
            Default::default(),
        );
        draw(cx);
        workspace.read_with(cx, |ws, _| {
            assert!(
                !ws.chats.tasks["main-chat"].plan.is_expanded(),
                "clicking near right edge of plan header should collapse it"
            );
        });

        // 5. Clicking dismiss button hides the card cleanly.
        let dismiss = cx
            .debug_bounds("plan-dismiss-btn")
            .expect("plan dismiss button bounds");
        cx.simulate_click(dismiss.center(), Default::default());
        draw(cx);
        workspace.read_with(cx, |ws, _| {
            assert!(!ws.chats.tasks["main-chat"].plan.is_visible());
        });
    }

    #[gpui::test]
    fn group_editor_inputs_pickers_and_remove_buttons_share_exact_height(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::Workspace;
        use crate::store::{Bot, BotDefaults};
        use crate::ui::Form;
        use gpui::component::ActiveTheme as _;

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let store = Store::open(data).unwrap();
        let mut library = store.library.clone();
        let bot = Bot {
            id: Uuid::new_v4(),
            name: "Sol".into(),
            agent: Agent::CodexChat,
            prompt: String::new(),
            defaults: BotDefaults::default(),
            avatar: None,
        };
        library.global_bots.push(bot.clone());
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
            ws.form = Some(Form::GroupEditor(None));
            ws.group_editor.add_bot(&bot, w, cx);
            ws
        });
        let _ = &workspace;

        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        cx.read(|cx| {
            assert!(
                !cx.theme().focus_ring,
                "outer focus_ring should be disabled so form controls never show a 1px gap"
            );
        });

        let name = cx
            .debug_bounds("group-editor-name-input")
            .expect("group name input bounds");
        let host = cx
            .debug_bounds("group-editor-host-picker")
            .expect("group host picker bounds");
        let nickname = cx
            .debug_bounds("group-editor-nickname-0")
            .expect("group member nickname input bounds");
        let config = cx
            .debug_bounds("group-editor-config-0")
            .expect("group member config picker bounds");
        let remove = cx
            .debug_bounds("group-editor-remove-0")
            .expect("group member remove button bounds");

        let heights = [
            ("name_input", f32::from(name.size.height)),
            ("host_picker", f32::from(host.size.height)),
            ("nickname_input", f32::from(nickname.size.height)),
            ("config_picker", f32::from(config.size.height)),
            ("remove_btn", f32::from(remove.size.height)),
        ];
        for (label, h) in heights {
            assert!(
                (h - 36.0).abs() <= 0.5,
                "{label} height should match ACTION_HEIGHT (36px), got {h:.1}px (all={heights:?})"
            );
        }
    }

    #[gpui::test]
    fn group_editor_supports_native_agents_and_session_upgrade_prefill(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::Workspace;
        use crate::{
            store::{Bot, BotDefaults, SessionLaunch},
            workspace::Command,
        };

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut store = Store::open(data).unwrap();
        let bot = Bot {
            id: Uuid::new_v4(),
            name: "Reviewer".into(),
            agent: Agent::AntigravityChat,
            prompt: "Review carefully".into(),
            defaults: BotDefaults::default(),
            avatar: None,
        };
        store.save_global_bot(bot.clone()).unwrap();
        store
            .create_session(
                "scratch",
                "solo-1".into(),
                "Solo Task".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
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
        let (tx, rx) = std::sync::mpsc::channel();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.tx = Some(tx);
            ws.view.library = library;
            ws.view.work_dir = work_dir;
            ws
        });

        // 1. Adding a native agent without requiring a global Bot saves a valid group,
        // including per-member model / thought effort / fast overrides.
        workspace.update_in(cx, |ws, w, cx| {
            ws.form = Some(crate::ui::Form::GroupEditor(None));
            ws.begin_group_editor_in("scratch".into(), None, w, cx);
            ws.group_editor.add_agent(Agent::CodexChat, w, cx);
            ws.group_editor.set_member_config_for_test(
                0,
                Some("gpt-5.4".into()),
                crate::store::DefaultThoughtLevel::High,
                Some(true),
            );
            ws.group_editor.name_set_for_test("原生协作群", w, cx);
            ws.save_group_editor(cx);
        });
        match rx
            .try_recv()
            .expect("should emit SaveGroup for native agent")
        {
            Command::SaveGroup(ws_id, group, additions) => {
                assert_eq!(ws_id, "scratch");
                assert_eq!(group.members.len(), 1);
                assert_eq!(group.members[0].model.as_deref(), Some("gpt-5.4"));
                assert_eq!(
                    group.members[0].effort,
                    crate::store::DefaultThoughtLevel::High
                );
                assert_eq!(group.members[0].fast, Some(true));
                assert_eq!(additions.len(), 1);
                assert_eq!(additions[0].agent, Agent::CodexChat);
                assert!(additions[0].bot_id.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }
        workspace.update(cx, |ws, _| ws.pending_command = None);

        // 2. Upgrading a 1v1 session prefills its agent as host and appends extra_bot.
        workspace.update_in(cx, |ws, w, cx| {
            ws.begin_upgrade_session_to_group("solo-1", Some(bot.id), w, cx);
        });
        workspace.read_with(cx, |ws, _| {
            assert!(matches!(ws.form, Some(crate::ui::Form::GroupEditor(None))));
            assert_eq!(ws.group_editor.upgrade_from_slug.as_deref(), Some("solo-1"));
        });
        workspace.update_in(cx, |ws, _, cx| {
            ws.save_group_editor(cx);
        });
        match rx.try_recv().expect("should emit SaveGroup for upgrade") {
            Command::SaveGroup(ws_id, group, additions) => {
                assert_eq!(ws_id, "scratch");
                assert_eq!(group.members.len(), 2);
                assert_eq!(group.host.as_deref(), Some(group.members[0].slug.as_str()));
                assert_eq!(additions.len(), 2);
                assert!(additions[0].bot_id.is_none());
                assert_eq!(additions[1].bot_id, Some(bot.id));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[gpui::test]
    fn persists_and_restores_session_model_and_parameters_across_client_restart(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let lib_dir = root.path().join("library");
        let mut store = Store::open(lib_dir.clone()).unwrap();
        let ws_id = store.library.scratch_workspace().unwrap().id.clone();
        store
            .create_session(
                &ws_id,
                "codex-s1".into(),
                "Codex 会话".into(),
                Agent::CodexChat,
                SessionLaunch::Active,
            )
            .unwrap();
        store
            .create_session(
                &ws_id,
                "agy-s2".into(),
                "Antigravity 会话".into(),
                Agent::AntigravityChat,
                SessionLaunch::Active,
            )
            .unwrap();

        let saved_codex = acp::SavedSession {
            id: SessionId::new("thread-codex-1"),
            cwd: root.path().to_path_buf(),
        };
        let saved_agy = acp::SavedSession {
            id: SessionId::new("session-agy-2"),
            cwd: root.path().to_path_buf(),
        };
        store.save_acp("codex-s1", saved_codex.clone()).unwrap();
        store.save_acp("agy-s2", saved_agy.clone()).unwrap();

        let codex_opts = |model: &str, effort: &str, speed: &str| {
            vec![
                SessionConfigOption::select(
                    "model",
                    "Model",
                    model.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("m-default", "Default"),
                        SessionConfigSelectOption::new("m-pro", "Pro"),
                    ],
                )
                .category(SessionConfigOptionCategory::Model),
                SessionConfigOption::select(
                    "reasoning_effort",
                    "Effort",
                    effort.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("low", "Low"),
                        SessionConfigSelectOption::new("medium", "Medium"),
                        SessionConfigSelectOption::new("xhigh", "XHigh"),
                    ],
                )
                .category(SessionConfigOptionCategory::ThoughtLevel),
                SessionConfigOption::select(
                    "service_tier",
                    "Speed",
                    speed.to_owned(),
                    vec![
                        SessionConfigSelectOption::new("default", "Standard"),
                        SessionConfigSelectOption::new("fast", "Fast"),
                    ],
                )
                .category(SessionConfigOptionCategory::Speed),
            ]
        };
        let agy_mode_only = || {
            vec![
                SessionConfigOption::select(
                    "mode",
                    "Mode",
                    "full-access".to_owned(),
                    vec![SessionConfigSelectOption::new("full-access", "Full access")],
                )
                .category(SessionConfigOptionCategory::Mode),
            ]
        };

        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.tx = Some(tx);
            ws.view.library = store.library.clone();
            ws.settings.chat_defaults.default_thought_level = settings::DefaultThoughtLevel::Low;
            ws.settings
                .chat_defaults
                .set_default_model(Agent::CodexChat, Some("m-default".into()));
            ws.settings
                .chat_defaults
                .set_default_model(Agent::AntigravityChat, Some("gemini-4-neon".into()));
            ws.ui_state.known_models.insert(
                "antigravity".into(),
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
            ws
        });

        let flush_store_commands = |store: &mut Store| {
            while let Ok(cmd) = rx.try_recv() {
                if let Command::SaveSessionConfig(slug, agent, session, cfg) = cmd {
                    store
                        .save_session_config(&slug, agent, session.as_ref(), cfg)
                        .unwrap();
                }
            }
        };

        // --- Part 1: Codex session saves model, thought_level, and speed ---
        let gen1 = Uuid::new_v4();
        let (core1, inbox1, _ack1) = yi_session::Session::connected(Uuid::new_v4());
        workspace.update_in(cx, |ws, w, cx| {
            let chat = ws.chats.tasks.entry("codex-s1".into()).or_default();
            chat.generation = gen1;
            chat.core = core1;
            ws.chat_event(
                "codex-s1",
                gen1,
                acp::Event::Ready(
                    saved_codex.clone(),
                    acp::Restore::Load,
                    Some(codex_opts("m-default", "medium", "default")),
                ),
                w,
                cx,
            );
            ws.chat_action(
                ChatAction::SetConfig(
                    "codex-s1".into(),
                    gen1,
                    SessionConfigId::new("model"),
                    SessionConfigValueId::new("m-pro"),
                ),
                w,
                cx,
            );
            let _ = inbox1.try_recv().expect("model SetConfig sent");
            ws.chat_event(
                "codex-s1",
                gen1,
                acp::Event::ConfigSet(Ok(codex_opts("m-pro", "medium", "default"))),
                w,
                cx,
            );
            ws.chat_action(
                ChatAction::SetConfig(
                    "codex-s1".into(),
                    gen1,
                    SessionConfigId::new("reasoning_effort"),
                    SessionConfigValueId::new("xhigh"),
                ),
                w,
                cx,
            );
            let _ = inbox1.try_recv().expect("effort SetConfig sent");
            ws.chat_event(
                "codex-s1",
                gen1,
                acp::Event::ConfigSet(Ok(codex_opts("m-pro", "xhigh", "default"))),
                w,
                cx,
            );
            ws.chat_action(
                ChatAction::SetConfig(
                    "codex-s1".into(),
                    gen1,
                    SessionConfigId::new("service_tier"),
                    SessionConfigValueId::new("fast"),
                ),
                w,
                cx,
            );
            let _ = inbox1.try_recv().expect("speed SetConfig sent");
            ws.chat_event(
                "codex-s1",
                gen1,
                acp::Event::ConfigSet(Ok(codex_opts("m-pro", "xhigh", "fast"))),
                w,
                cx,
            );
        });
        flush_store_commands(&mut store);

        // --- Part 2: Antigravity fallback model session saves chosen model ---
        let gen2 = Uuid::new_v4();
        let (core2, inbox2, _ack2) = yi_session::Session::connected(Uuid::new_v4());
        workspace.update_in(cx, |ws, w, cx| {
            ws.view.library = store.library.clone();
            let chat = ws.chats.tasks.entry("agy-s2".into()).or_default();
            chat.generation = gen2;
            chat.core = core2;
            ws.chat_event(
                "agy-s2",
                gen2,
                acp::Event::Ready(saved_agy.clone(), acp::Restore::Load, Some(agy_mode_only())),
                w,
                cx,
            );
            // Initial missing model default fires once for unconfigured legacy session.
            let _ = inbox2.try_recv().expect("initial default fallback model");
            ws.chat_event(
                "agy-s2",
                gen2,
                acp::Event::ConfigSet(Ok(agy_mode_only())),
                w,
                cx,
            );
            // User switches fallback model to gemini-4-carbon.
            ws.chat_action(
                ChatAction::SetConfig(
                    "agy-s2".into(),
                    gen2,
                    SessionConfigId::new("model"),
                    SessionConfigValueId::new("gemini-4-carbon"),
                ),
                w,
                cx,
            );
            let _ = inbox2.try_recv().expect("manual fallback model SetConfig");
            ws.chat_event(
                "agy-s2",
                gen2,
                acp::Event::ConfigSet(Ok(agy_mode_only())),
                w,
                cx,
            );
        });
        flush_store_commands(&mut store);
        drop(store);

        // --- Part 3: Simulate client restart from persisted workspace.json ---
        let reopened = Store::open(lib_dir).unwrap();
        let gen1_restart = Uuid::new_v4();
        let (core1_r, inbox1_r, _ack1_r) = yi_session::Session::connected(Uuid::new_v4());
        let gen2_restart = Uuid::new_v4();
        let (core2_r, inbox2_r, _ack2_r) = yi_session::Session::connected(Uuid::new_v4());
        workspace.update_in(cx, |ws, w, cx| {
            ws.chats.tasks.clear();
            ws.view.library = reopened.library.clone();

            // Reopen Codex session: runtime boots with defaults, host restores m-pro -> xhigh -> fast.
            let chat1 = ws.chats.tasks.entry("codex-s1".into()).or_default();
            chat1.generation = gen1_restart;
            chat1.core = core1_r;
            ws.chat_event(
                "codex-s1",
                gen1_restart,
                acp::Event::Ready(
                    saved_codex.clone(),
                    acp::Restore::Load,
                    Some(codex_opts("m-default", "medium", "default")),
                ),
                w,
                cx,
            );
            assert!(matches!(
                inbox1_r.try_recv().expect("restore model"),
                yi_session::worker::Request::Send(
                    acp::Input::SetConfig(id, val, SessionConfigOptionCategory::Model),
                    None
                ) if id.0.as_ref() == "model" && val.0.as_ref() == "m-pro"
            ));
            ws.chat_event(
                "codex-s1",
                gen1_restart,
                acp::Event::ConfigSet(Ok(codex_opts("m-pro", "medium", "default"))),
                w,
                cx,
            );
            assert!(matches!(
                inbox1_r.try_recv().expect("restore effort"),
                yi_session::worker::Request::Send(
                    acp::Input::SetConfig(id, val, SessionConfigOptionCategory::ThoughtLevel),
                    None
                ) if id.0.as_ref() == "reasoning_effort" && val.0.as_ref() == "xhigh"
            ));
            ws.chat_event(
                "codex-s1",
                gen1_restart,
                acp::Event::ConfigSet(Ok(codex_opts("m-pro", "xhigh", "default"))),
                w,
                cx,
            );
            assert!(matches!(
                inbox1_r.try_recv().expect("restore speed"),
                yi_session::worker::Request::Send(
                    acp::Input::SetConfig(id, val, SessionConfigOptionCategory::Speed),
                    None
                ) if id.0.as_ref() == "service_tier" && val.0.as_ref() == "fast"
            ));
            ws.chat_event(
                "codex-s1",
                gen1_restart,
                acp::Event::ConfigSet(Ok(codex_opts("m-pro", "xhigh", "fast"))),
                w,
                cx,
            );
            assert!(inbox1_r.is_empty());

            // Reopen Antigravity fallback session: restores gemini-4-carbon instead of global default gemini-4-neon.
            let chat2 = ws.chats.tasks.entry("agy-s2".into()).or_default();
            chat2.generation = gen2_restart;
            chat2.core = core2_r;
            ws.chat_event(
                "agy-s2",
                gen2_restart,
                acp::Event::Ready(saved_agy.clone(), acp::Restore::Load, Some(agy_mode_only())),
                w,
                cx,
            );
            assert!(matches!(
                inbox2_r.try_recv().expect("restore fallback model"),
                yi_session::worker::Request::Send(
                    acp::Input::SetConfig(id, val, SessionConfigOptionCategory::Model),
                    None
                ) if id.0.as_ref() == "model" && val.0.as_ref() == "gemini-4-carbon"
            ));
            ws.chat_event(
                "agy-s2",
                gen2_restart,
                acp::Event::ConfigSet(Ok(agy_mode_only())),
                w,
                cx,
            );
            assert_eq!(
                ws.chats.tasks["agy-s2"]
                    .fallback_model
                    .as_ref()
                    .map(|m| m.value.0.as_ref()),
                Some("gemini-4-carbon")
            );
            assert!(inbox2_r.is_empty());
        });
    }

    #[gpui::test]
    fn question_card_wraps_radio_labels_inside_bounds_and_guides_multi_question_flow(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;
        use crate::question::{ChoiceOption, FieldKind, OtherOption, Question, QuestionField};

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        let ws_id = store.library.scratch_workspace().unwrap().id.clone();
        store
            .create_session(
                &ws_id,
                "q-chat".into(),
                "提问布局与交互".into(),
                Agent::AntigravityChat,
                SessionLaunch::Active,
            )
            .unwrap();
        let library = store.library.clone();
        let work_dir = library.directory().map(std::path::Path::to_path_buf);
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let question = Question {
            source: String::new(),
            message: "The agent has 2 questions.".into(),
            fields: vec![
                QuestionField {
                    id: "q0".into(),
                    label: "第 2 点「群聊不触发等待审批 / 等待回答」，工具权限希望采用哪种策略？".into(),
                    description: None,
                    required: false,
                    kind: FieldKind::Choice {
                        options: vec![
                            ChoiceOption {
                                value: "opt_a".into(),
                                label: "(Recommended) 群成员默认开启全权限 (Full Access)；若底层仍触发审批或提问弹窗则自动拦截，让模型在群里 @我 说明".into(),
                                description: None,
                            },
                            ChoiceOption {
                                value: "opt_b".into(),
                                label: "不自动开全权限；凡是触发需审批的操作或提问弹窗一律自动拒绝，让模型先在群里 @我 请示".into(),
                                description: None,
                            },
                        ],
                        multiple: false,
                        other: Some(OtherOption {
                            field_id: Some("q0_other".into()),
                            label: "其他".into(),
                            description: None,
                            secret: false,
                            default: String::new(),
                            min: None,
                            max: None,
                        }),
                        default: Vec::new(),
                        min: None,
                        max: None,
                    },
                },
                QuestionField {
                    id: "q1".into(),
                    label: "第 5 点「群聊长消息处理」".into(),
                    description: None,
                    required: false,
                    kind: FieldKind::Choice {
                        options: vec![ChoiceOption {
                            value: "fold".into(),
                            label: "默认折叠超长输出".into(),
                            description: None,
                        }],
                        multiple: false,
                        other: None,
                        default: Vec::new(),
                        min: None,
                        max: None,
                    },
                },
            ],
        };

        let (core, inbox, _ack) = yi_session::Session::connected(Uuid::new_v4());
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.view.library = library;
            ws.view.work_dir = work_dir;

            let mut chat = Chat {
                core,
                ..Chat::default()
            };
            chat.core.phase = Phase::Prompting;
            let token = Uuid::new_v4();
            let q = chat.core.ask(token, question).unwrap();
            let card = questions::QuestionCard::new(token, q, w, cx);
            chat.question_cards.insert(token, card);
            ws.chats.tasks.insert("q-chat".into(), chat);
            ws
        });
        let _ = &workspace;

        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        // 1. Long option text wraps strictly inside the radio option card right padding.
        for (opt, (card_sel, body_sel)) in [
            ("question-option-card-0-0", "question-option-body-0-0"),
            ("question-option-card-0-1", "question-option-body-0-1"),
        ]
        .into_iter()
        .enumerate()
        {
            let card_b = cx.debug_bounds(card_sel).expect("radio option card bounds");
            let body_b = cx.debug_bounds(body_sel).expect("radio option body bounds");
            assert!(
                f32::from(body_b.right()) <= f32::from(card_b.right()) - 7.0,
                "option {opt} text body overflowed card right border: body={body_b:?}, card={card_b:?}"
            );
        }

        // 2. At 0/2 answered, Submit is hidden and Next is shown.
        assert!(
            cx.debug_bounds("question-submit-btn").is_none(),
            "submit should not appear when 0/2 questions are answered"
        );
        assert!(
            cx.debug_bounds("question-next-btn").is_some(),
            "next should appear on question 1"
        );

        // 3. Selecting an option on Question 1 (1/2 answered) keeps Next visible alongside secondary Submit;
        //    advancing to Question 2 allows submitting 1/2 (skipping optional Question 2).
        let first_opt = cx
            .debug_bounds("question-option-card-0-0")
            .expect("first option card");
        cx.simulate_click(first_opt.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        let next_btn = cx
            .debug_bounds("question-next-btn")
            .expect("next button still present on Q1");
        assert!(cx.debug_bounds("question-submit-btn").is_some());

        cx.simulate_click(next_btn.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("question-next-btn").is_none(),
            "next should hide on last question"
        );
        let submit_btn = cx
            .debug_bounds("question-submit-btn")
            .expect("submit button on last question");
        cx.simulate_click(submit_btn.center(), Default::default());
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(matches!(
            inbox.try_recv().expect("submitted answer"),
            yi_session::worker::Request::Send(
                acp::Input::Answer(_, Answer::Submit(values)),
                None
            ) if values.len() == 1 && values[0].0 == "q0"
        ));
    }
}
