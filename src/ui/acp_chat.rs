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
    base::motion::{Transition, transition},
    component::menu::{DropdownMenu, PopupMenuItem},
};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

mod attachments;
mod background;
mod cache;
pub(in crate::ui) mod cli;
mod collaboration;
mod collaboration_card;
mod composer;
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

#[derive(Clone)]
pub(super) enum ChatAction {
    Open(String),
    Send(String, Uuid),
    AddAttachments(String, Uuid),
    TriggerMention,
    Queued(Uuid, Uuid, QueuedAction),
    ReorderQueued(Uuid, Uuid, Uuid),
    ResumeQueue(Uuid),
    SetConfig(String, Uuid, SessionConfigId, SessionConfigValueId),
    Cancel(String, Uuid),
    Decide(String, Uuid, Uuid, PermissionOptionId),
    SelectQuestionTab(String, Uuid, Uuid, usize),
    SelectAnswer(String, Uuid, Uuid, usize, usize),
    SubmitAnswer(String, Uuid, Uuid, bool),
    ScrollToBottom(String),
    ToggleActivity(Uuid, usize, bool),
    ToggleThought(Uuid, usize),
    ToggleTool(Uuid, ToolCallId),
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
            if session.archived || Some(session.slug.as_str()) == active_slug {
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
            Some(Arc::new(Self {
                id: option.id.clone(),
                category: category.clone(),
                current: select.current_value.clone(),
                choices,
            }))
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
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
                let slot = chat.models.as_ref()?;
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

#[derive(Default)]
struct Chat {
    generation: Uuid,
    connection: Option<acp::worker::Client>,
    session: Option<acp::SavedSession>,
    restore: Option<acp::Restore>,
    models: Option<Arc<SelectConfig>>,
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
            let entry = self.entries.len();
            let posted = acp::worker::Posted {
                display: message.attachments.prompt_text(&message.text).into_owned(),
                notification: false,
                images: Vec::new(),
                message: Some(message.id),
                group: None,
                steer: Some(entry),
                at: chrono::Utc::now(),
            };
            let sent = self.send_recorded(
                acp::Input::Steer {
                    entry,
                    text: message.text.clone(),
                    attachments: message.attachments.clone(),
                },
                Some(posted),
            );
            if sent {
                if let Some(turn) = &mut self.active_turn {
                    turn.messages.push(message.id);
                    self.message_replies.start(message.id, Some(entry));
                }
                let text = message.attachments.prompt_text(&message.text).into_owned();
                self.add_user_message(
                    text,
                    previews,
                    message.attachments.images.clone(),
                    Some(SteerStatus::Pending),
                );
                self.error = None;
                self.follow_reply();
            }
            sent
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
        self.thoughts =
            SelectConfig::from_category(&config, SessionConfigOptionCategory::ThoughtLevel);
        self.speeds = SelectConfig::from_category(&config, SessionConfigOptionCategory::Speed);
        self.modes = SelectConfig::from_category(&config, SessionConfigOptionCategory::Mode);
    }

    fn disconnect(&mut self, error: String) {
        self.send_on_connect = false;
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
        let same_session = self.cache_session.as_ref() == Some(&session.id);
        if staging.entries.is_empty() && restore != acp::Restore::Load {
            if same_session {
                self.usage.merge(staging.usage);
                if !staging.plan.plans.is_empty() && staging.plan.plans != self.plan.plans {
                    let prev_revision = self.plan.revision;
                    self.plan = staging.plan;
                    self.plan.revision = self.plan.revision.max(prev_revision).wrapping_add(1);
                }
                if let Some(agent) = agent {
                    if agent != Agent::CodexChat {
                        self.reply_keys = ReplyKeys::antigravity();
                    }
                    if let Some(dir) = reply_timing_dir {
                        match ReplyTimings::load(dir, slug, &session.id) {
                            Ok(timings) => self.attach_reply_timings_preserving(timings),
                            Err(error) => self.timing_error = Some(format!("{error:#}")),
                        }
                    }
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
            self.plan = staging.plan;
            self.usage = staging.usage;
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
        if same_session && cache::same_transcript(self, &staging) {
            // Upgrade tools in place with full live payloads (preserving user expansion)
            // while keeping visible entries, Transcript layout cache, and scroll position.
            for (id, prev_tool) in &self.tools {
                if prev_tool.expanded
                    && let Some(live_tool) = staging.tools.get_mut(id)
                {
                    live_tool.expanded = true;
                }
            }
            self.tools = staging.tools;
            self.subagent_poll = None;
            self.subagent_poll_generation = Uuid::nil();
            self.subagent_poll_count = 0;
            self.reply_timings = staging.reply_timings;
            self.reply_keys = staging.reply_keys;
            self.timing_error = staging.timing_error;
            if staging.last_activity_at.is_some() {
                self.last_activity_at = staging.last_activity_at;
            }
            let mut meta_changed = false;
            if staging.usage != acp::ContextUsage::default() && staging.usage != self.usage {
                self.usage.merge(staging.usage);
                meta_changed = true;
            }
            if staging.plan.plans != self.plan.plans {
                let prev_revision = self.plan.revision;
                self.plan = staging.plan;
                self.plan.revision = self.plan.revision.max(prev_revision).wrapping_add(1);
                meta_changed = true;
            } else if staging.plan.anchor_entry.is_some()
                && self.plan.anchor_entry != staging.plan.anchor_entry
            {
                self.plan.anchor_entry = staging.plan.anchor_entry;
                meta_changed = true;
            }
            self.showing_cache = false;
            return ReconcileOutcome {
                transcript_replaced: false,
                should_save_cache: meta_changed,
            };
        }

        cache::preserve_ui_state(self, &mut staging);
        if same_session && staging.usage == acp::ContextUsage::default() {
            staging.usage = self.usage.clone();
        }
        self.entries = staging.entries;
        self.tools = staging.tools;
        self.subagent_states.clear();
        self.subagent_poll = None;
        self.subagent_poll_generation = Uuid::nil();
        self.subagent_poll_count = 0;
        self.turn_timings = staging.turn_timings;
        self.activity_expanded = staging.activity_expanded;
        self.plan = staging.plan;
        self.usage = staging.usage;
        self.fork_context = staging.fork_context;
        self.fork_expanded = staging.fork_expanded;
        self.reply_timings = staging.reply_timings;
        self.reply_keys = staging.reply_keys;
        self.timing_error = staging.timing_error;
        self.last_activity_at = staging.last_activity_at;
        self.reading = ReadingState::Following;
        self.transcript = Transcript::default();
        self.showing_cache = false;
        self.cache_session = Some(session.id.clone());
        ReconcileOutcome {
            transcript_replaced: true,
            should_save_cache: true,
        }
    }

    /// Reconciles a background-prepared `ReplayBuffer` into `self` on the UI thread with O(1) moves.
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

        if same_session && cache::same_transcript_buffer(self, &buffer) {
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
            let mut meta_changed = false;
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
            self.showing_cache = false;
            return ReconcileOutcome {
                transcript_replaced: false,
                should_save_cache: meta_changed,
            };
        }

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
        self.reading = ReadingState::Following;
        self.transcript = Transcript::default();
        self.showing_cache = false;
        self.cache_session = Some(session.id.clone());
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
        self.transcript.sync_with_plan(
            &self.entries,
            running,
            visible,
            self.plan.anchor_entry,
            self.plan.revision,
        );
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
    tasks: HashMap<String, Chat>,
    failed_cli_creations: VecDeque<cli::FailedCliCreation>,
    callback_retry: bool,
    queues: Result<MessageQueues, String>,
    reply_timing_dir: Option<PathBuf>,
    session_cache: Option<cache::CacheWriter>,
    attachment_dir: PathBuf,
    provider_configs: HashMap<Agent, serde_json::Value>,
    popup: PopupState,
    popup_scroll: UniformListScrollHandle,
    file_index_dir: Option<PathBuf>,
    file_index: Vec<WorkspaceEntry>,
    file_index_loading: Option<PathBuf>,
    details_tab: details::DetailsTab,
    details_expanded: HashSet<details::DetailsSection>,
    instruction_files_dir: Option<PathBuf>,
    instruction_files: Vec<String>,
    pub(super) search_open: bool,
    search_input: Entity<InputState>,
    search_matches: Vec<usize>,
    search_cursor: usize,
    search_jump_seq: u64,
}

impl Chats {
    pub(super) fn has_open_popup(&self) -> bool {
        self.popup.is_open()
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

    pub(super) fn save_session_cache(&self, slug: &str, fallback_session: Option<&acp::SavedSession>) {
        if let (Some(writer), Some(chat)) = (&self.session_cache, self.tasks.get(slug)) {
            writer.save_chat(slug, chat, fallback_session);
        }
    }

    pub(super) fn flush_session_cache(&self) {
        if let Some(writer) = &self.session_cache {
            writer.flush(Duration::from_secs(2));
        }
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
                    s.sync_composer_popup(w, cx);
                    s.persist_active_draft(cx);
                }
                InputEvent::PressEnter {
                    shift: false,
                    secondary: false,
                } => {
                    if s.chats.popup.is_open() && s.confirm_composer_popup(w, cx) {
                        return;
                    }
                    if s.settings.general.send_key == SendKey::Enter {
                        s.send_chat_input(w, cx);
                    }
                }
                _ => {}
            }
            cx.notify();
        })
        .detach();
        cx.observe(&input, |s, input, cx| {
            if s.view.library.active_group().is_none()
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
            if let Some(slug) = task(&s.view).map(|t| t.slug.clone())
                && let Some(chat) = s.chats.tasks.get_mut(&slug)
            {
                chat.transcript.remeasure_diagram_rows(&chat.entries);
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
            tasks: HashMap::new(),
            failed_cli_creations: VecDeque::new(),
            callback_retry: false,
            queues,
            reply_timing_dir,
            session_cache: session_cache_dir.map(cache::CacheWriter::new),
            attachment_dir,
            provider_configs: HashMap::new(),
            popup: PopupState::default(),
            popup_scroll: UniformListScrollHandle::default(),
            file_index_dir: None,
            file_index: Vec::new(),
            file_index_loading: None,
            details_tab: details::DetailsTab::default(),
            details_expanded: HashSet::new(),
            instruction_files_dir: None,
            instruction_files: Vec::new(),
            search_open: false,
            search_input,
            search_matches: Vec::new(),
            search_cursor: 0,
            search_jump_seq: 0,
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

    pub fn archive(&mut self, slug: &str) {
        self.tasks.remove(slug);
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
    fn send_chat_input(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(task) = task(&self.view)
            && let Some(chat) = self.chats.tasks.get(&task.slug)
        {
            self.click(
                Click::Chat(ChatAction::Send(task.slug.clone(), chat.generation)),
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
        if let Some(task) = task(&self.view)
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
            if should_hydrate
                && let Some(saved) = &next_acp
            {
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

    fn bind_transcript_scroll(
        slug: &str,
        transcript: &Transcript,
        cx: &mut Context<Self>,
    ) {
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
        if file_len <= cache::SYNC_LOAD_MAX_BYTES && !has_images {
            let Some(cached) = cache::load_hydrated(&cache_dir, None, slug, &saved.id) else {
                return false;
            };
            self.apply_hydrated_cache(slug, cached, cx);
            return true;
        }
        // Oversized cache file or persisted user images: read, parse, and decode PNGs
        // off the UI thread so loading animations stay smooth.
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
        let Some(task) = task(&self.view) else {
            return;
        };
        if self.form.is_none() {
            let slug = task.slug.clone();
            self.notices.mark_read_for_session(&slug);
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
                self.run(Command::SelectSession(origin_slug), cx);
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
        let slug = task.slug.clone();
        let provider_available = self.settings.can_use_provider(task.agent);
        if let ChatAction::Open(target) = &action {
            if *target == slug {
                self.open_chat(&slug, w, cx);
            }
            return;
        }
        let chat = self.chats.tasks.entry(slug.clone()).or_default();
        match action {
            ChatAction::SetConfig(target, generation, id, value)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.phase == Phase::Idle =>
            {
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
                .map(|m| m.category.clone());
                if let Some(category) = selected
                    && chat.send(acp::Input::SetConfig(
                        id.clone(),
                        value.clone(),
                        category.clone(),
                    ))
                {
                    chat.phase = if category == SessionConfigOptionCategory::Mode {
                        chat.requested_mode = Some(PermissionMode { id, value });
                        Phase::SwitchingMode
                    } else {
                        Phase::SwitchingModel
                    };
                    chat.error = None;
                }
            }
            ChatAction::Send(target, generation)
                if provider_available
                    && target == slug
                    && generation == chat.generation
                    && chat.phase.accepts_input()
                    && chat.attachment_import.is_none() =>
            {
                let text = self.chats.input.read(cx).value().to_string();
                let has_attachments = !chat.draft_attachments.is_empty();
                if text.trim().is_empty() && !has_attachments {
                    return;
                }
                self.chats.popup.close();
                let (attachments, previews) = attachments::payload(&chat.draft_attachments);
                let queue = self.chats.queues.as_ref().ok().and_then(|q| q.get(&slug));
                if chat.phase.is_running() || queue.is_some() {
                    if task.draft {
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
                                self.chats.input.update(cx, |i, cx| i.set_value("", w, cx));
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
                let current_name = task.name.clone();
                let is_draft = task.can_configure();
                let was_empty = chat.entries.is_empty();
                let attachment_title = attachments.files.first().map(|file| file.name.clone());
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
                    self.chats.input.update(cx, |i, cx| i.set_value("", w, cx));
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
                    if is_draft && task.bot_id.is_none() {
                        self.agent = task.agent;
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
                    && chat.phase.accepts_input()
                    && chat.attachment_import.is_none() =>
            {
                self.choose_chat_attachments(slug, generation, cx);
                return;
            }
            ChatAction::TriggerMention if provider_available && chat.phase.accepts_input() => {
                self.chats.popup.dismissed = None;
                self.chats.input.update(cx, |input, cx| {
                    input.focus(w, cx);
                    let current = input.value();
                    let before = &current[..input.selected_range().start];
                    if !matches!(composer::detect_trigger(before, before.len()), Some(t) if t.kind == composer::TriggerKind::Mention && t.query.is_empty()) {
                        let trigger = if before.is_empty() || before.ends_with(char::is_whitespace) { "@" } else { " @" };
                        input.replace_text_in_range(None, trigger, w, cx);
                    }
                });
                self.sync_composer_popup(w, cx);
                cx.notify();
                return;
            }
            ChatAction::ReorderQueued(generation, from_id, to_id)
                if generation == chat.generation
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
            ChatAction::Queued(generation, id, action)
                if generation == chat.generation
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
                        if self.chats.input.read(cx).value().is_empty()
                            && chat.draft_attachments.is_empty()
                            && chat.attachment_import.is_none()
                            && chat.phase.accepts_input() =>
                    {
                        if chat.save_queue(queues, &slug, next) {
                            chat.draft_attachments = DraftAttachment::restored(message.attachments);
                            self.chats.input.update(cx, |i, cx| {
                                references::restore(i, &message.text, w, cx);
                            });
                            self.persist_active_draft(cx);
                            self.chats.input.focus_handle(cx).focus(w, cx);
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
            ChatAction::ResumeQueue(generation)
                if provider_available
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
            ChatAction::ToggleActivity(generation, first, open)
                if chat.generation == generation =>
            {
                chat.activity_expanded.insert(first, open);
            }
            ChatAction::ToggleThought(generation, index) if chat.generation == generation => {
                if let Some(Entry::Thought { expanded, .. }) = chat.entries.get_mut(index) {
                    *expanded = !*expanded;
                }
            }
            ChatAction::ToggleTool(generation, id) if chat.generation == generation => {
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
        let Some(chat) = self
            .chats
            .tasks
            .get_mut(slug)
            .filter(|chat| chat.generation == generation)
        else {
            return;
        };
        let selected = if let Some(id) = self.view.library.active_group() {
            chat.group_turn.is_some()
                && self
                    .view
                    .library
                    .member_group(slug)
                    .is_some_and(|g| g.id == id)
        } else {
            task(&self.view).is_some_and(|task| task.slug == slug)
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
                    timing.steer = result.is_err().then_some(SteerStatus::Unconfirmed);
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
                let advance_queue =
                    chat.phase != Phase::Cancelling && reason == StopReason::EndTurn;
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
                }
                chat.permissions.clear();
                chat.questions.clear();
                chat.phase = Phase::Idle;
                let outcome = ReplyOutcome::from(reason);
                if let ReplyOutcome::Failed(error) = &outcome {
                    chat.error = Some(error.clone());
                }
                chat.finish_turn(outcome);
                quota_activity = true;
                save_cache_after = true;
                if reason == StopReason::Cancelled {
                    chat.interrupt_tools("本轮已取消");
                }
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
                    chat.send_queued(queues, slug, 0, false);
                }
            }
            acp::Event::End(_) => {}
            acp::Event::PromptError(error) => {
                chat.send_on_connect = false;
                chat.finish_turn(ReplyOutcome::Failed(error.clone()));
                chat.interrupt_tools("请求失败，结果待核对");
                chat.permissions.clear();
                chat.questions.clear();
                chat.phase = Phase::Idle;
                chat.error = Some(error);
                save_cache_after = true;
            }
            acp::Event::Disconnected(error) => {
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
            self.run(Command::SelectGroup(Some(group_id)), cx);
            return;
        }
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
            crate::notify::AlertKind::Completed | crate::notify::AlertKind::Mention => {
                general.notify_on_complete
            }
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
        };
        if !window.is_window_active() {
            crate::notify::send_windows_toast(&format!("yi-code · {title}"), &body);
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
        let can_type = !busy && provider_available && (phase.accepts_input() || phase.is_opening());
        let saved = task.acp.as_ref().or_else(|| {
            chat.and_then(|chat| {
                chat.session
                    .as_ref()
                    .filter(|_| chat.restore != Some(acp::Restore::Unavailable))
            })
        });
        let mut transcript = col()
            .id("acp-transcript")
            .role(Role::Log)
            .aria_label("聊天记录")
            .relative()
            .flex_1()
            .min_h_0()
            .gap_2()
            .items_center();
        let visible_chat = chat.filter(|chat| {
            !phase.is_opening() || *phase == Phase::LoadingConfig || chat.showing_cache
        });
        if let Some(chat) = visible_chat {
            let slug = task.slug.clone();
            let list_state = chat.transcript.list.clone();
            let scroll_slug = slug.clone();
            let render_row = cx.processor(move |s, index, window, cx| {
                s.transcript_row(&slug, &s.chats.tasks[&slug], index, window, cx)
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
                    list(chat.transcript.list.clone(), render_row)
                        .w(px(transcript_width))
                        .flex_shrink_0()
                        .flex_1()
                        .min_h_0()
                        .pt_4()
                        .pb_3(),
                );
        }
        let empty_entries = visible_chat.is_none_or(|chat| chat.transcript.list.item_count() == 0);
        let restoring =
            empty_entries && saved.is_some() && (*phase == Phase::Offline || phase.is_opening());
        let landing = empty_entries && !restoring;
        let exiting_landing = chat.is_some_and(|chat| chat.exiting_landing);
        let can_configure = task.can_configure()
            && empty_entries
            && !busy
            && queue.is_none()
            && matches!(phase, Phase::Idle | Phase::Connecting | Phase::Offline)
            && (*phase != Phase::Offline || saved.is_none());
        if restoring {
            if phase.is_opening() {
                transcript = transcript.justify_center().child(connection_indicator(
                    "正在恢复会话…",
                    false,
                    cx,
                ));
            } else {
                transcript = transcript
                    .justify_center()
                    .child(agent_icon(task.agent, cx).with_size(px(30.)))
                    .child(heading("恢复已保存的会话"))
                    .child(hint("从原工作目录恢复已保存的会话。", cx));
            }
        }
        let send_button = if *phase == Phase::Offline {
            if !provider_available {
                hint(provider_notice, cx).into_any_element()
            } else if self.view.work_dir.is_some() {
                self.button(
                    "chat-open",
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
                    "chat-retry-worktree",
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
            let has_text = !self.chats.input.read(cx).value().trim().is_empty();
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
                        format!("加入队列（{send_key}）")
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
            let primary = Button::new("chat-action")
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
                        Button::new("chat-stop")
                            .ghost()
                            .icon(gpui::assets::IconName::Pause)
                            .size(px(32.))
                            .rounded(px(9.))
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
            self.render_composer_popup(cx)
        } else {
            None
        };
        let composer = col()
            .id("chat-composer")
            .flex_shrink_0()
            .px_3p5()
            .pt_3()
            .pb_2p5()
            .gap_2()
            .rounded(px(18.))
            .bg(surfaces.composer)
            .border_1()
            .border_color(if self.chats.input.focus_handle(cx).is_focused(window) {
                cx.theme().ring
            } else {
                surfaces.accent_edge
            })
            .shadow(Surfaces::pane_shadow(cx))
            .when(input_enabled, |d| {
                d.on_drop(cx.listener(|s, paths: &ExternalPaths, _, cx| {
                    if let Some((slug, generation)) = s.attachment_target() {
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
                            .id("fork-context-banner")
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
                                    .id("fork-context-banner-text")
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
                                Button::new("clear-fork-seed")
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
                            .id("draft-attachments")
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
                    self.composer_input(cx)
                        .capture_action(cx.listener(
                            |s, _: &gpui::component::input::Paste, _, cx| {
                                if s.paste_chat_attachments(cx) {
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .child(
                            Textarea::new(&self.chats.input)
                                .token(|token, _, _| {
                                    let text = token.token().text().clone();
                                    div()
                                        .id(("chat-reference", token.range().start))
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(text.clone()).build(w, cx)
                                        })
                                        .child(gpui::component::input::InputToken::new(token))
                                })
                                .appearance(false)
                                .aria_label("聊天消息")
                                .disabled(!can_type),
                        ),
                )
            })
            .when(*phase != Phase::Offline && !provider_available, |d| {
                d.child(hint(provider_notice, cx))
            })
            .child(
                row()
                    .gap_2()
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .gap_1()
                            .when_some(chat.filter(|_| *phase != Phase::Offline), |d, chat| {
                                let action =
                                    ChatAction::AddAttachments(task.slug.clone(), chat.generation);
                                d.child(
                                    Button::new("chat-add-attachments")
                                        .ghost()
                                        .icon(gpui::assets::IconName::Paperclip)
                                        .size(px(30.))
                                        .rounded(px(9.))
                                        .accessibility_label("添加附件")
                                        .tooltip("添加附件 · 支持多选、拖入、Ctrl+V")
                                        .disabled(
                                            !input_enabled || chat.attachment_import.is_some(),
                                        )
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(Click::Chat(action.clone()), w, cx)
                                        })),
                                )
                                .child(
                                    Button::new("chat-trigger-mention")
                                        .ghost()
                                        .icon(gpui::assets::IconName::AtSign)
                                        .size(px(30.))
                                        .rounded(px(9.))
                                        .accessibility_label("引用工作台数据")
                                        .tooltip("引用会话、模型、文件等（@）")
                                        .disabled(!input_enabled)
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.click(Click::Chat(ChatAction::TriggerMention), w, cx)
                                        })),
                                )
                                .child(div().w(px(1.)).h(px(16.)).mx_1().bg(surfaces.line))
                            })
                            .child(self.model_selector(task, chat, send_ready, cx))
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
                                self.thought_selector(task, chat, send_ready, cx),
                                |d, el| d.child(el),
                            )
                            .when_some(self.speed_selector(task, chat, send_ready, cx), |d, el| {
                                d.child(el)
                            }),
                    )
                    .when_some(self.mode_selector(task, chat, send_ready, cx), |d, el| {
                        d.child(el)
                    })
                    .child(send_button),
            );
        let dock_spring = SpringAnimation::new(SpringConfig::new(220.0, 28.0, 1.0))
            .to(if landing { 1.0_f32 } else { 0.0_f32 })
            .with_epsilon(0.001);
        let hero_spring = SpringAnimation::new(SpringConfig::new(220.0, 28.0, 1.0))
            .to(if landing { 1.0_f32 } else { 0.0_f32 })
            .with_epsilon(0.001);
        let viewport_h = f32::from(window.viewport_size().height);
        let bottom_lift = (viewport_h - 360.0).max(0.0) * 0.50;
        let active_bot_present = task
            .bot_id
            .and_then(|id| self.view.library.global_bot(id))
            .is_some();
        let hero_h = 108.0_f32
            + if active_bot_present { 26.0 } else { 0.0 }
            + if can_configure { 46.0 } else { 0.0 }
            + if can_configure && !self.view.library.global_bots.is_empty() {
                46.0
            } else {
                0.0
            };
        let show_hero = landing || exiting_landing;
        col()
            .key_context("YiChat")
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .when_some(self.view.library.member_group(&task.slug),|d,group| {
                d.child(row().px_3().py_1().child(self.button("return-to-group",format!("返回群聊 · {}",group.name),Click::Run(Command::SelectGroup(Some(group.id))),busy,cx).small().ghost()))
            })
            .when_some(self.collaboration_origin(task, cx), |d, link| d.child(link))
            .when(self.chats.search_open, |d| {
                d.child(self.render_chat_search_bar(window, cx))
            })
            .child(transcript_viewport(
                transcript,
                visible_chat,
                task,
                window,
                cx,
            ))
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
                        .rounded(px(14.))
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.28))
                        .bg(cx.theme().danger.opacity(0.06))
                        .px_3p5()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .child(
                            col()
                                .flex_1()
                                .min_w(px(220.))
                                .gap_1()
                                .child(error_message("acp-error", error, cx))
                                .when(logging_in, |c| c.child(hint(wait_hint, cx).text_xs())),
                        )
                        .child(
                            row()
                                .gap_2()
                                .flex_shrink_0()
                                .child(
                                    Button::new("chat-auth-login")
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
                                    Button::new("chat-auth-settings")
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
                    d.child(chat_column().py_2().child(banner))
                } else {
                    d.child(
                        chat_column()
                            .py_2()
                            .child(error_message("acp-error", error, cx)),
                    )
                }
            })
            .when_some(
                chat.and_then(|chat| chat.queue_error.as_ref()),
                |d, error| {
                    d.child(
                        chat_column()
                            .py_2()
                            .child(error_message("queue-error", error, cx)),
                    )
                },
            )
            .when_some(
                chat.and_then(|chat| chat.timing_error.as_ref()),
                |d, error| {
                    d.child(chat_column().py_2().child(error_message(
                        "reply-timing-error",
                        error,
                        cx,
                    )))
                },
            )
            .when(show_hero, |d| {
                let active_bot = task
                    .bot_id
                    .and_then(|id| self.view.library.global_bot(id));
                let in_project = self
                    .view
                    .library
                    .session_workspace(&task.slug)
                    .is_some_and(|(project, _, _)| !project.scratch);
                let agent_capsule = segment_group(cx).flex_wrap().justify_center().children(
                    Agent::ALL
                        .into_iter()
                        .enumerate()
                        .filter(|(_, agent)| self.settings.provider_enabled(*agent))
                        .map(|(i, a)| {
                            self.segment_pill(
                                ("chat-agent", i),
                                a.name(),
                                agent_icon(a, cx),
                                task.agent == a,
                                !can_configure || !self.settings.can_use_provider(a),
                                Some(format!("使用 {} 对话", a.name())),
                                Click::ConfigureSession(task.slug.clone(), a),
                                cx,
                            )
                        }),
                );
                let bot_capsule =
                    (can_configure && !self.view.library.global_bots.is_empty()).then(|| {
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
                                    !self.settings.can_use_provider(bot.agent),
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
                    .when(can_configure, |col| {
                        col.child(
                            row()
                                .mt_1()
                                .gap_2p5()
                                .flex_wrap()
                                .justify_center()
                                .child(agent_capsule),
                        )
                    })
                    .children(bot_capsule);
                d.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .overflow_hidden()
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
                                    el.h(px(0.)).opacity(0.)
                                } else if t >= 0.995 {
                                    el.opacity(1.)
                                } else {
                                    el.h(px(hero_h * t)).opacity(fade)
                                }
                            },
                        ),
                )
            })
            .child(
                self.composer_panels(task, chat, cx)
                    .when_some(chat.zip(queue), |d, (chat, queue)| {
                        d.child(
                            self.message_queue(chat, queue, busy, provider_available, window, cx)
                                .flex_shrink_0(),
                        )
                    })
                    .when_some(popup_panel, |d, panel| d.child(panel))
                    .child(composer),
            )
            .child(div().w_full().flex_shrink_0().with_spring(
                SharedString::from(format!("composer-dock-{}", task.slug)),
                dock_spring,
                move |el, p| {
                    let t = p.clamp(0.0, 1.0);
                    el.h(px((bottom_lift * t).max(0.0)))
                },
            ))
            .when(show_floating_details, |d| {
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

    fn composer_panels(&self, task: &Conversation, chat: Option<&Chat>, cx: &Context<Self>) -> Div {
        let column = chat_column().pb_3().gap_2().min_h_0();
        let Some(chat) = chat else { return column };
        if chat.permissions.is_empty() {
            return column.when_some(chat.questions.front(), |d, card| {
                d.child(self.question_card(card, chat, task, cx))
            });
        }
        let approvals = col()
            .id(SharedString::from(format!("approvals-{}", task.slug)))
            .role(Role::Group)
            .aria_label("会话审批")
            .min_h_0()
            .max_h(px(APPROVAL_MAX_HEIGHT))
            .overflow_hidden();
        if let [permission] = chat.permissions.as_slice() {
            return column.child(approvals.child(self.permission(0, permission, chat, task, cx)));
        }
        let cards = chat.permissions.iter().enumerate().map(|(i, permission)| {
            self.permission(i, permission, chat, task, cx)
                .flex_shrink_0()
        });
        column.child(
            scroll_edges::VerticalScroll::new(approvals.gap_2().children(cards))
                .max_h(px(APPROVAL_MAX_HEIGHT)),
        )
    }

    fn model_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let models = chat.and_then(|chat| chat.models.as_ref());
        let name = models.map(|m| m.current_name());
        let label = name.unwrap_or_else(|| match chat.map(|c| (&c.phase, c.showing_cache)) {
            Some((Phase::Connecting, true)) => "正在恢复会话…",
            None | Some((Phase::Offline | Phase::Connecting, _)) => "连接后选择模型",
            Some((Phase::LoadingConfig, _)) => "正在加载会话配置…",
            _ => "运行时默认模型",
        });
        let button = Button::new(SharedString::from(format!("chat-model-{}", task.slug)))
            .small()
            .ghost()
            .icon(agent_icon(task.agent, cx).with_size(px(15.)))
            .child(div().max_w(px(180.)).truncate().child(label.to_owned()))
            .accessibility_label(format!("选择模型 · {label}"))
            .tooltip(format!("模型 · {label}"))
            .dropdown_caret(true);
        let Some((chat, models)) = chat
            .zip(models)
            .filter(|(_, m)| enabled && !m.choices.is_empty())
        else {
            return button.disabled(true).into_any_element();
        };
        let models = models.clone();
        let slug = task.slug.clone();
        let generation = chat.generation;
        let workspace = cx.weak_entity();
        button
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(280.));
                for choice in &models.choices {
                    let action = ChatAction::SetConfig(
                        slug.clone(),
                        generation,
                        models.id.clone(),
                        choice.value.clone(),
                    );
                    let workspace = workspace.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.name.clone())
                            .checked(choice.value == models.current)
                            .on_click(move |_, w, cx| {
                                let _ = workspace.update(cx, |s, cx| {
                                    s.click(Click::Chat(action.clone()), w, cx)
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn thought_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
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
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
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
                })
                .into_any_element(),
        )
    }

    fn speed_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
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
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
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
                })
                .into_any_element(),
        )
    }

    fn mode_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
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
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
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
    ) -> Div {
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
        composer_panel(&surfaces)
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
            .child(panel_footer().flex_wrap().justify_end().children(choices))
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
    col().w_full().max_w(px(CHAT_COLUMN_MAX_WIDTH)).mx_auto().px_5()
}

fn composer_panel(surfaces: &Surfaces) -> Div {
    col()
        .w_full()
        .min_w_0()
        .rounded(px(14.))
        .border_1()
        .border_color(surfaces.line)
        .bg(surfaces.card)
        .p_2()
        .gap_1()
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
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Div {
    let has_messages = chat.is_some_and(|chat| !chat.entries.is_empty());
    let viewport = col()
        .relative()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .child(transcript)
        .when(has_messages, |d| d.child(div().h_3().flex_shrink_0()));
    let show = chat.is_some_and(|chat| chat.reading != ReadingState::Following);
    let visibility = transition(
        ("chat-scroll-to-bottom", task.slug.clone()),
        if show { 1.0_f32 } else { 0.0 },
        Transition::new(Duration::from_millis(200)),
        window,
        cx,
    );
    if !show && visibility == 0.0 {
        return viewport;
    }
    let slug = task.slug.clone();
    let action = Click::Chat(ChatAction::ScrollToBottom(slug.clone()));
    let surface = Surfaces::new(cx).floating;
    let button = Button::new("chat-scroll-to-bottom")
        .custom(
            ButtonCustomVariant::new(cx)
                .color(surface)
                .hover(surface.blend(cx.theme().secondary_hover))
                .active(surface.blend(cx.theme().button_active)),
        )
        .icon(Icon::new(IconName::ArrowDown).opacity(visibility))
        .size(px(ACTION_HEIGHT))
        .rounded(cx.theme().radius_full())
        // The custom variant blends its default fill with transparency.
        .bg(surface)
        .border_1()
        .border_color(cx.theme().border)
        .disabled(!show)
        .tab_stop(show)
        .accessibility_label("回到底部")
        .tooltip("回到底部")
        .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)));
    viewport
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
        .child(
            col()
                .absolute()
                .bottom(px((ACTION_HEIGHT + 8.) * visibility - ACTION_HEIGHT))
                .left_0()
                .right_0()
                .items_center()
                .gap_1()
                .when(
                    chat.is_some_and(|chat| chat.reading == ReadingState::UnreadReply),
                    |d| {
                        d.child(
                            label("chat-unread", "有新消息")
                                .rounded_full()
                                .bg(surface)
                                .px_2()
                                .py_0p5()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM),
                        )
                    },
                )
                .child(button),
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

impl Workspace {
    fn composer_input(&self, cx: &Context<Self>) -> Div {
        div()
            .key_context(if self.chats.popup.is_open() {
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
            .on_action(cx.listener(|s, _: &SendChat, w, cx| {
                if s.confirm_composer_popup(w, cx) {
                    return;
                }
                if s.view.library.active_group().is_some() {
                    s.send_group_input(w, cx);
                } else {
                    s.send_chat_input(w, cx);
                }
            }))
    }

    pub(super) fn dismiss_composer_popup(&mut self, cx: &mut Context<Self>) {
        if !self.chats.popup.is_open() {
            return;
        }
        if self.view.library.active_group().is_some() {
            self.chats.popup.close();
            cx.notify();
            return;
        }
        let (text, cursor) = {
            let input = self.chats.input.read(cx);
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

    fn sync_composer_popup(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let accepts_input = task(&self.view)
            .and_then(|task| self.chats.tasks.get(&task.slug))
            .is_some_and(|chat| chat.phase.accepts_input());
        if !accepts_input {
            self.chats.popup.close();
            return;
        }
        if self.chats.input.update(cx, |input, cx| {
            !input.selected_range().is_empty() || input.marked_text_range(w, cx).is_some()
        }) {
            self.chats.popup.close();
            return;
        }
        let input = self.chats.input.read(cx);
        self.chats.popup.sync(&input.value(), input.cursor());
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
        if let Some(id) = self.view.library.active_group()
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
        let Some(task) = task(&self.view) else {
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
        if !matches!(item.action, PopupAction::Insert(_))
            || trigger.kind != composer::TriggerKind::Mention
        {
            self.chats.popup.close();
        }
        if !matches!(item.action, PopupAction::GroupMention(_)) {
            let input = self.chats.input.read(cx);
            if composer::detect_trigger(&input.value(), input.cursor()).as_ref() != Some(&trigger) {
                return;
            }
        }
        match item.action {
            PopupAction::GroupMention(name) => self.apply_group_mention(trigger, &name, w, cx),
            PopupAction::Reference(text) => {
                let result = self.chats.input.update(cx, |input, cx| {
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
                self.chats.input.update(cx, |input, cx| {
                    input.focus(w, cx);
                    input.set_selected_range(trigger.range, cx);
                    input.replace_text_in_range(None, &replacement, w, cx);
                });
            }
            PopupAction::Local(cmd) => {
                self.chats.input.update(cx, |input, cx| {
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
                        self.chats
                            .input
                            .update(cx, |input, cx| input.set_value("", w, cx));
                        if let Some(slug) = task(&self.view).map(|t| t.slug.clone())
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
        let trigger = self.chats.popup.trigger.as_ref()?;
        let in_group = self.view.library.active_group().is_some();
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
            composer_panel(&surfaces)
                .id("composer-trigger-popup")
                .role(Role::List)
                .aria_label(title)
                .flex_shrink_0()
                .child(
                    panel_header(icon, cx.theme().ring)
                        .child(
                            label(
                                "composer-trigger-title",
                                title.trim_start_matches(['@', '#', '/']).trim_start(),
                            )
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                        )
                        .child(
                            hint("↑↓ 选择 · Enter/Tab 确认 · Esc 关闭", cx)
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::NORMAL),
                        ),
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
                        "composer-trigger-list",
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
        assert_eq!(prev_top.item_ix, 3, "should start pinned inside the last reply");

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

        assert!(saw_row0, "should reach row 0 when scrolling upward to the top");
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
}
