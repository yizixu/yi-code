use super::*;
use crate::{
    acp,
    attachment::{Attachments, ImageAttachment},
    question::{Answer, Question},
    store::{
        Conversation, Library, MessageQueues, PermissionMode, QueuedMessage, ReplyTiming,
        ReplyTimings,
    },
};
use agent_client_protocol::v1::schema::{
    AvailableCommand, ContentBlock, PermissionOptionId, PermissionOptionKind,
    RequestPermissionRequest, SessionConfigId, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigSelectOption, SessionConfigSelectOptions,
    SessionConfigValueId, SessionUpdate, StopReason, ToolCallContent, ToolCallId, ToolCallLocation,
    ToolCallStatus,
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
pub(in crate::ui) mod cli;
mod composer;
mod details;
mod links;
mod plan;
mod questions;
mod queue;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ForkTurn {
    pub(super) speaker: String,
    pub(super) body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Default, PartialEq, Eq)]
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
        SendKey::Enter => "继续对话，输入 @ 引用文件，/ 使用命令".into(),
        SendKey::ControlEnter => "继续对话，输入 @ 引用文件，/ 使用命令（Ctrl+Enter 发送）".into(),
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

#[derive(Default, PartialEq, Eq)]
enum ReadingState {
    #[default]
    Following,
    History,
    UnreadReply,
}

struct ActiveTurn {
    first_entry: usize,
    started_at: Instant,
    messages: Vec<Uuid>,
}

#[derive(Clone, Debug)]
enum DefaultConfigStep {
    Model(String),
    ThoughtLevel(settings::DefaultThoughtLevel),
    FullAccess,
}

impl DefaultConfigStep {
    fn category(&self) -> SessionConfigOptionCategory {
        match self {
            Self::Model(_) => SessionConfigOptionCategory::Model,
            Self::ThoughtLevel(_) => SessionConfigOptionCategory::ThoughtLevel,
            Self::FullAccess => SessionConfigOptionCategory::Mode,
        }
    }
}

#[derive(Default)]
struct Chat {
    generation: Uuid,
    connection: Option<acp::Connection>,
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
    active_turn: Option<ActiveTurn>,
    message_replies: MessageReplies,
    tools: HashMap<ToolCallId, Tool>,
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
        has_saved_mode: bool,
    ) {
        if self.defaults_enqueued {
            return;
        }
        self.defaults_enqueued = true;
        if let Some(model) = defaults.default_model(agent) {
            self.pending_defaults
                .push_back(DefaultConfigStep::Model(model.to_owned()));
        }
        if defaults.default_thought_level != settings::DefaultThoughtLevel::Auto {
            self.pending_defaults
                .push_back(DefaultConfigStep::ThoughtLevel(
                    defaults.default_thought_level,
                ));
        }
        if defaults.default_full_access && !has_saved_mode {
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
            if category == SessionConfigOptionCategory::ThoughtLevel
                && self.has_explicit_config(&SessionConfigOptionCategory::Model)
            {
                // The available thought levels can change after the model switch.
                return false;
            }
            let step = self
                .pending_defaults
                .pop_front()
                .expect("default step checked");
            match step {
                DefaultConfigStep::Model(target) => {
                    let selected = self.models.as_ref().and_then(|models| {
                        let choice = models.choices.iter().find(|choice| {
                            choice.value.0.eq_ignore_ascii_case(&target)
                                || choice.name.eq_ignore_ascii_case(&target)
                        })?;
                        (models.current != choice.value)
                            .then(|| (models.id.clone(), choice.value.clone()))
                    });
                    if let Some((id, value)) = selected
                        && self.send(acp::Input::SetConfig(
                            id,
                            value,
                            SessionConfigOptionCategory::Model,
                        ))
                    {
                        self.phase = Phase::SwitchingModel;
                        self.applying_default = true;
                        return true;
                    }
                }
                DefaultConfigStep::ThoughtLevel(level) => {
                    let selected = self.thoughts.as_ref().and_then(|thoughts| {
                        let value = level.match_choice(&thoughts.choices)?;
                        (thoughts.current != value).then(|| (thoughts.id.clone(), value))
                    });
                    if let Some((id, value)) = selected
                        && self.send(acp::Input::SetConfig(
                            id,
                            value,
                            SessionConfigOptionCategory::ThoughtLevel,
                        ))
                    {
                        self.phase = Phase::SwitchingModel;
                        self.applying_default = true;
                        return true;
                    }
                }
                DefaultConfigStep::FullAccess => {
                    let selected = self.modes.as_ref().and_then(|modes| {
                        let value = settings::match_full_access_choice(&modes.choices)?;
                        (modes.current != value).then(|| (modes.id.clone(), value))
                    });
                    if let Some((id, value)) = selected
                        && self.send(acp::Input::SetConfig(
                            id.clone(),
                            value.clone(),
                            SessionConfigOptionCategory::Mode,
                        ))
                    {
                        self.requested_mode = Some(PermissionMode { id, value });
                        self.phase = Phase::SwitchingMode;
                        self.applying_default = true;
                        return true;
                    }
                }
            }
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
        self.phase == Phase::Prompting && self.permissions.is_empty() && self.questions.is_empty()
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
        message_id: Option<Uuid>,
    ) -> bool {
        let (fork_parsed, display_source) = match parse_fork_context_message(&text) {
            Some((fork, clean)) => (Some(fork), clean),
            None => (None, text.clone()),
        };
        let display = attachments.prompt_text(&display_source).into_owned();
        if self.start_prompt_with_display(text, display, attachments, previews, message_id) {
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
        message_id: Option<Uuid>,
    ) -> bool {
        let saved_images = attachments.images.clone();
        if !self.send(acp::Input::Prompt(wire_text, attachments)) {
            return false;
        }
        self.phase = Phase::Prompting;
        self.error = None;
        self.add_user_message(display, previews, saved_images, None);
        if let Some(id) = message_id {
            self.message_replies.start(id, None);
        }
        self.active_turn = Some(ActiveTurn {
            first_entry: self.entries.len(),
            started_at: Instant::now(),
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
            let sent = self.send(acp::Input::Steer {
                entry,
                text: message.text.clone(),
                attachments: message.attachments.clone(),
            });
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
                Some(message.id),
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
        let timing = ReplyTiming {
            completed_at_ms: chrono::Utc::now().timestamp_millis(),
            elapsed: turn.started_at.elapsed(),
        };
        self.last_activity_at = chrono::DateTime::from_timestamp_millis(timing.completed_at_ms)
            .map(|time| time.with_timezone(&chrono::Local));
        self.message_replies
            .finish(turn.messages, &self.entries[turn.first_entry..], outcome);
        let mut last_reply = None;
        for entry in &mut self.entries[turn.first_entry - 1..] {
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
        if self.phase.is_opening() {
            self.entries.clear();
            self.transcript = Transcript::default();
            self.activity_expanded.clear();
            self.tools.clear();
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

    fn send(&mut self, input: acp::Input) -> bool {
        if self.connection.as_ref().is_some_and(|c| c.send(input)) {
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
            self.plan.apply_plan(plan);
            return;
        }
        if let SessionUpdate::PlanUpdate(plan_update) = update {
            self.plan.apply_plan_update(plan_update);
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
}

pub(super) struct Chats {
    pub input: Entity<TextareaState>,
    tasks: HashMap<String, Chat>,
    failed_cli_creations: VecDeque<cli::FailedCliCreation>,
    queues: Result<MessageQueues, String>,
    reply_timing_dir: Option<PathBuf>,
    attachment_dir: PathBuf,
    provider_configs: HashMap<Agent, serde_json::Value>,
    popup: PopupState,
    popup_scroll: ScrollHandle,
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
                chat.generation = Uuid::new_v4();
                chat.attachment_import = None;
                chat.connection = None;
                chat.phase = Phase::Offline;
            }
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

    pub(super) fn queue_first_prompt(&mut self, slug: &str, text: String) -> anyhow::Result<Uuid> {
        self.queue_first_prompt_with_attachments(slug, text, Attachments::default())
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
                    s.sync_composer_popup(cx);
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
            queues,
            reply_timing_dir,
            attachment_dir,
            provider_configs: HashMap::new(),
            popup: PopupState::default(),
            popup_scroll: ScrollHandle::new(),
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
            (self.session_status(session) == SessionStatus::Unread)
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
                        chat.transcript.sync(&chat.entries, true);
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
                    chat.transcript.sync(&chat.entries, true);
                }
            }
            self.drive_cli_job(slug);
        }
    }

    pub fn archive(&mut self, slug: &str) {
        self.tasks.remove(slug);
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
        let matches = chat
            .transcript
            .search_rows(&chat.entries, &chat.tools, &query);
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
                            .font_family(MONO)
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
            let chat = self.chats.tasks.entry(next.clone()).or_default();
            if self.form.is_none() {
                chat.unread_completed_at = None;
            }
            let draft = chat.draft.as_str();
            self.chats
                .input
                .update(cx, |i, cx| i.set_value(draft, w, cx));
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
        let (connection, events) = match acp::Connection::open(task, dir, host) {
            Ok(connection) => connection,
            Err(error) => {
                chat.disconnect(format!("{error:#}"));
                return;
            }
        };
        chat.phase = Phase::Connecting;
        chat.error = None;
        chat.usage = acp::ContextUsage::default();
        chat.injected_prompt = None;
        chat.connected_at = Some(chrono::Local::now());
        chat.entries.clear();
        chat.activity_expanded.clear();
        chat.active_turn = None;
        chat.reply_keys = ReplyKeys::default();
        chat.reply_timings = None;
        chat.timing_error = None;
        chat.tools.clear();
        chat.plan.clear();
        chat.pending_defaults.clear();
        chat.applying_default = false;
        chat.defaults_enqueued = false;
        chat.reading = ReadingState::Following;
        chat.transcript = Transcript::default();
        let generation = Uuid::new_v4();
        chat.generation = generation;
        chat.attachment_import = None;
        chat.connection = Some(connection);
        let scroll_slug = slug.clone();
        chat.transcript.list.set_scroll_handler(cx.listener(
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
        cx.spawn_in(w, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this
                    .update_in(cx, |s, w, cx| s.chat_event(&slug, generation, event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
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
                cx.notify();
            }
            return;
        }
        if let ChatAction::SelectPlan(target, index) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.plan.select(index);
                cx.notify();
            }
            return;
        }
        if let ChatAction::DismissPlan(target) = action {
            if let Some(chat) = self.chats.tasks.get_mut(&target) {
                chat.plan.dismiss();
                cx.notify();
            }
            return;
        }
        if let ChatAction::OpenForkOrigin(origin_slug) = action {
            if self
                .view
                .library
                .sessions()
                .any(|session| session.slug == origin_slug)
            {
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
                let is_draft = task.draft;
                let was_empty = chat.entries.is_empty();
                let attachment_title = attachments.files.first().map(|file| file.name.clone());
                let fork_seed = chat.pending_fork.take();
                let display = attachments.prompt_text(&text).into_owned();
                let wire_text = if let Some(fork) = &fork_seed {
                    format!("{}{FORK_PROMPT_DELIMITER}{text}", fork.context_prompt)
                } else {
                    text.clone()
                };
                if chat.start_prompt_with_display(wire_text, display, attachments, previews, None) {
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
                            derive_title(&text)
                        };
                        (title != current_name).then_some(title)
                    } else if let Some(bot_prefix) = current_name.strip_suffix(" · 新话题") {
                        let topic = if text.trim().is_empty() && has_attachments {
                            attachment_title
                                .map_or_else(|| "图片消息".into(), |name| derive_title(&name))
                        } else {
                            derive_title(&text)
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
                    let current = input.value().to_string();
                    let (next, changed) = composer::append_mention_trigger(&current);
                    let position = composer::byte_offset_to_position(&next, next.len());
                    if changed {
                        input.replace_all(next, w, cx);
                    }
                    input.set_cursor_position(position, w, cx);
                });
                self.sync_composer_popup(cx);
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
                                i.set_value(message.text, w, cx);
                            });
                            self.chats.input.focus_handle(cx).focus(w, cx);
                        }
                    }
                    QueuedAction::Remove => {
                        chat.save_queue(queues, &slug, next);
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
        chat.transcript
            .sync(&chat.entries, chat.active_turn.is_some());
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
        let selected = task(&self.view).is_some_and(|task| task.slug == slug);
        let agent = self
            .view
            .library
            .sessions()
            .find(|task| task.slug == slug)
            .map(|task| task.agent);
        let refresh_git = matches!(event, acp::Event::End(_))
            && chat.active_turn.is_some()
            && self.view.is_git
            && selected;
        let mut config_updated = false;
        let mut cli_error: Option<String> = None;
        let mut disconnected: Option<String> = None;
        let mut alert_kind: Option<crate::notify::AlertKind> = None;
        let background = !selected || !w.is_window_active();
        match event {
            acp::Event::InjectedPrompt(prompt) => {
                chat.injected_prompt = Some(prompt);
                cx.notify();
                return;
            }
            acp::Event::HistoryLoaded => {
                if chat.phase != Phase::Connecting || chat.entries.is_empty() {
                    return;
                }
                chat.extract_fork_context_from_history(&self.view.library, slug);
                chat.phase = Phase::LoadingConfig;
            }
            acp::Event::Ready(session, restore, config) => {
                chat.extract_fork_context_from_history(&self.view.library, slug);
                if let Some(config) = config {
                    chat.apply_config(config);
                    config_updated = true;
                }
                chat.session = Some(session.clone());
                chat.restore = Some(restore);
                let task = self.view.library.sessions().find(|task| task.slug == slug);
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
                let is_brand_new =
                    task.and_then(|task| task.acp.as_ref()).is_none() && chat.entries.is_empty();
                let saved_mode = task.and_then(|task| task.permission_mode.as_ref());
                if is_brand_new && let Some(agent) = agent {
                    chat.enqueue_defaults(
                        agent,
                        &self.settings.chat_defaults,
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
                if let Some(Entry::Message(_, _, _, details)) = chat.entries.iter_mut().rev().find(|entry| {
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
                let was_default = chat.applying_default;
                chat.applying_default = false;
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
                            } else if !restoring {
                                let task = self
                                    .view
                                    .library
                                    .sessions()
                                    .find(|task| task.slug == slug && !task.archived);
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
                if !advance_queue {
                    chat.send_on_connect = false;
                }
                if !selected && advance_queue {
                    chat.unread_completed_at = Some(chrono::Local::now());
                }
                if background && advance_queue {
                    alert_kind = Some(crate::notify::AlertKind::Completed);
                }
                chat.permissions.clear();
                chat.questions.clear();
                chat.phase = Phase::Idle;
                let outcome = match reason {
                    StopReason::EndTurn => ReplyOutcome::Completed,
                    StopReason::Cancelled => ReplyOutcome::Cancelled,
                    StopReason::Refusal => ReplyOutcome::Failed("运行时拒绝继续".into()),
                    StopReason::MaxTokens => ReplyOutcome::Failed("回复达到长度上限".into()),
                    StopReason::MaxTurnRequests => {
                        ReplyOutcome::Failed("本轮达到请求次数上限".into())
                    }
                    _ => ReplyOutcome::Failed("运行时报告了未知结束原因".into()),
                };
                if let ReplyOutcome::Failed(error) = &outcome {
                    chat.error = Some(error.clone());
                }
                chat.finish_turn(outcome);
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
            }
            acp::Event::Disconnected(error) => {
                disconnected = Some(error);
            }
        }
        let cached_snapshot = config_updated.then(|| cli::chat_config_json(chat));
        let discovered_models = config_updated
            .then(|| chat.models.as_ref().map(|models| models.choices.clone()))
            .flatten();
        let ready_to_send = chat.phase == Phase::Idle;
        if let (Some(agent), Some(snapshot)) = (agent, cached_snapshot) {
            self.chats.cache_provider_config(agent, snapshot);
        }
        if let (Some(agent), Some(choices)) = (agent, discovered_models) {
            self.cache_discovered_models(agent, &choices, cx);
        }
        if ready_to_send
            && let Some(chat) = self.chats.tasks.get_mut(slug)
            && chat.send_on_connect(&mut self.chats.queues, slug)
        {
            chat.transcript.sync(&chat.entries, true);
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
            chat.transcript
                .sync(&chat.entries, chat.active_turn.is_some());
        }
        if refresh_git {
            self.run_silent(Command::RefreshGit);
        }
        if let Some(kind) = alert_kind {
            self.notify_chat_event(slug, kind, w, cx);
        }
        cx.notify();
    }

    fn notify_chat_event(
        &self,
        slug: &str,
        kind: crate::notify::AlertKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let general = self.settings.general;
        let enabled_for_kind = match kind {
            crate::notify::AlertKind::Completed => general.notify_on_complete,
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
        let (title, body) = match kind {
            crate::notify::AlertKind::Approval => {
                ("需要审批", format!("{session_name} 正在等待你的权限确认"))
            }
            crate::notify::AlertKind::Question => {
                ("等待回答", format!("{session_name} 提出了需要回答的问题"))
            }
            crate::notify::AlertKind::Completed => {
                ("回复已完成", format!("{session_name} 已完成本轮回复"))
            }
        };
        if !window.is_window_active() {
            crate::notify::send_windows_toast(&format!("yi-code · {title}"), &body);
        } else {
            let notice = match kind {
                crate::notify::AlertKind::Approval | crate::notify::AlertKind::Question => {
                    notification::Notification::warning(body).title(title)
                }
                crate::notify::AlertKind::Completed => {
                    notification::Notification::info(body).title(title)
                }
            };
            window.push_notification(notice, cx);
        }
    }

    pub(super) fn render_chat(
        &self,
        task: &Conversation,
        show_floating_details: bool,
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
        let visible_chat = chat.filter(|_| !phase.is_opening() || *phase == Phase::LoadingConfig);
        if let Some(chat) = visible_chat {
            let slug = task.slug.clone();
            let render_row = cx.processor(move |s, index, window, cx| {
                s.transcript_row(&slug, &s.chats.tasks[&slug], index, window, cx)
                    .into_any_element()
            });
            transcript = transcript.child(
                list(chat.transcript.list.clone(), render_row)
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .pt_4()
                    .pb_3(),
            );
        }
        let empty_entries = visible_chat.is_none_or(|chat| chat.entries.is_empty());
        let restoring =
            empty_entries && saved.is_some() && (*phase == Phase::Offline || phase.is_opening());
        let landing = empty_entries && !restoring;
        let exiting_landing = chat.is_some_and(|chat| chat.exiting_landing);
        let can_configure = empty_entries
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
            self.render_composer_popup(task, chat, cx)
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
                let popup_open = self.chats.popup.is_open();
                d.child(
                    div()
                        .key_context(if popup_open {
                            "YiChatInput YiChatPopup"
                        } else {
                            "YiChatInput"
                        })
                        .capture_action(cx.listener(
                            |s, _: &gpui::component::input::Paste, _, cx| {
                                if s.paste_chat_attachments(cx) {
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .on_action(cx.listener(|s, _: &PopupUp, _, cx| {
                            s.move_composer_popup(-1, cx);
                        }))
                        .on_action(cx.listener(|s, _: &PopupDown, _, cx| {
                            s.move_composer_popup(1, cx);
                        }))
                        .on_action(cx.listener(|s, _: &PopupConfirm, w, cx| {
                            if !s.confirm_composer_popup(w, cx) {
                                cx.propagate();
                            }
                        }))
                        .on_action(cx.listener(|s, _: &PopupDismiss, _, cx| {
                            s.dismiss_composer_popup(cx);
                        }))
                        .on_action(cx.listener(|s, _: &SendChat, w, cx| {
                            if s.chats.popup.is_open() && s.confirm_composer_popup(w, cx) {
                                return;
                            }
                            s.send_chat_input(w, cx);
                        }))
                        .child(
                            Textarea::new(&self.chats.input)
                                .appearance(false)
                                .aria_label("聊天消息")
                                .disabled(!input_enabled),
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
                                        .accessibility_label("引用文件")
                                        .tooltip("引用文件（@）")
                                        .disabled(!input_enabled)
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.click(Click::Chat(ChatAction::TriggerMention), w, cx)
                                        })),
                                )
                                .child(div().w(px(1.)).h(px(16.)).mx_1().bg(surfaces.line))
                            })
                            .child(self.model_selector(task, chat, send_ready, cx))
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
                    } else if agent == Agent::CodeBuddyChat {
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
                chat_column()
                    .pb_3()
                    .gap_2()
                    .min_h_0()
                    .when_some(
                        chat.and_then(|chat| self.plan_card(chat, task, cx)),
                        |d, card| d.child(card),
                    )
                    .when_some(
                        chat.filter(|chat| !chat.permissions.is_empty()),
                        |d, chat| {
                            let approvals = col()
                                .id(SharedString::from(format!("approvals-{}", task.slug)))
                                .role(Role::Group)
                                .aria_label("会话审批")
                                .min_h_0()
                                .max_h(px(APPROVAL_MAX_HEIGHT))
                                .overflow_hidden();
                            if let [permission] = chat.permissions.as_slice() {
                                d.child(
                                    approvals.child(self.permission(0, permission, chat, task, cx)),
                                )
                            } else {
                                d.child(
                                    scroll_edges::VerticalScroll::new(approvals.gap_2().children(
                                        chat.permissions.iter().enumerate().map(
                                            |(i, permission)| {
                                                self.permission(i, permission, chat, task, cx)
                                                    .flex_shrink_0()
                                            },
                                        ),
                                    ))
                                    .max_h(px(APPROVAL_MAX_HEIGHT)),
                                )
                            }
                        },
                    )
                    .when_some(
                        chat.filter(|chat| chat.permissions.is_empty())
                            .and_then(|chat| Some((chat, chat.questions.front()?))),
                        |d, (chat, card)| d.child(self.question_card(card, chat, task, cx)),
                    )
                    .when_some(chat.zip(queue), |d, (chat, queue)| {
                        d.child(
                            self.message_queue(chat, queue, busy, provider_available, cx)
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
        div()
            .id(id)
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
            .when(!disabled && !selected, |d| {
                d.on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
            })
            .when_some(tip, |d, tip| {
                d.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
            })
    }

    fn model_selector(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        enabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let models = chat.and_then(|chat| chat.models.as_ref());
        let name = models.map(|m| {
            m.choices
                .iter()
                .find(|c| c.value == m.current)
                .map_or(m.current.0.as_ref(), |c| c.name.as_str())
        });
        let label = name.unwrap_or_else(|| match chat.map(|c| &c.phase) {
            None | Some(Phase::Offline | Phase::Connecting) => "连接后选择模型",
            Some(Phase::LoadingConfig) => "正在加载会话配置…",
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
        let surfaces = Surfaces::new(cx);
        let surface = surfaces.preview.blend(surfaces.warning.opacity(0.12));
        col()
            .min_h_0()
            .max_h(px(APPROVAL_MAX_HEIGHT))
            .bg(surface)
            .border_1()
            .border_color(Surfaces::new(cx).warning.opacity(0.50))
            .rounded_md()
            .p_3()
            .gap_2()
            .child(
                scroll_edges::VerticalScroll::new(
                    col()
                        .min_h_0()
                        .gap_2()
                        .overflow_x_hidden()
                        .id(SharedString::from(format!(
                            "approval-details-{}",
                            permission.token
                        )))
                        .child(
                            label(("acp-approval", index), format!("请求审批 · {title}"))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .when_some(operation, |d, operation| {
                            d.child(hint(format!("操作类型　{operation}"), cx))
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
                            .text_sm(),
                        ),
                )
                .scrollbar(),
            )
            .child(row().gap_2().flex_shrink_0().flex_wrap().children(choices))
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

pub(super) fn chat_column() -> Div {
    col().w_full().max_w(px(820.)).mx_auto().px_5()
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
    pub(super) fn dismiss_composer_popup(&mut self, cx: &mut Context<Self>) {
        if !self.chats.popup.is_open() {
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
        let Some(task) = task(&self.view).cloned() else {
            self.chats.popup.close();
            cx.notify();
            return;
        };
        let len = self
            .composer_popup_items(&task, self.chats.tasks.get(&task.slug))
            .len();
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
        self.chats.popup_scroll.scroll_to_item(next);
        cx.notify();
    }

    fn confirm_composer_popup(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.chats.popup.is_open() {
            return false;
        }
        let Some(task) = task(&self.view).cloned() else {
            self.chats.popup.close();
            return false;
        };
        let items = self.composer_popup_items(&task, self.chats.tasks.get(&task.slug));
        if items.is_empty() {
            return false;
        }
        let idx = self.chats.popup.selected.min(items.len() - 1);
        self.apply_popup_item(items[idx].clone(), w, cx);
        true
    }

    fn sync_composer_popup(&mut self, cx: &mut Context<Self>) {
        let (text, cursor) = {
            let input = self.chats.input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        self.chats.popup.sync(&text, cursor);
        if self.chats.popup.trigger.as_ref().is_some_and(|trigger| {
            matches!(
                trigger.kind,
                composer::TriggerKind::Mention | composer::TriggerKind::Context
            )
        }) {
            self.ensure_workspace_file_index(cx);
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
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn composer_popup_items(&self, task: &Conversation, chat: Option<&Chat>) -> Vec<PopupItem> {
        let Some(trigger) = &self.chats.popup.trigger else {
            return Vec::new();
        };
        let empty_cmds = Vec::new();
        let commands = chat.map_or(empty_cmds.as_slice(), |c| c.available_commands.as_slice());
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
        composer::build_popup_items(
            trigger,
            task.agent,
            self.view.is_git,
            &self.view.branch,
            &self.view.files,
            files,
            commands,
            &siblings,
            bots,
        )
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
            .filter(|c| c.generation == generation)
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
        let can_inline = is_latest_agent_message(&chat.entries, index)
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
                && chat.start_prompt_with_display(wire_text, display, attachments, previews, None)
            {
                chat.follow_reply();
                cx.notify();
            }
            return;
        }
        if !self.settings.can_use_provider(agent) {
            self.error = Some(format!(
                "{} 当前不可用，请在供应商设置中检查。",
                agent.name()
            ));
            cx.notify();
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
            self.error = Some(format!("无法创建重生成会话 · {error:#}"));
            cx.notify();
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
            self.discard_first_prompt(&new_slug);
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
            self.error = Some(format!(
                "{} 当前不可用，请在供应商设置中检查。",
                agent.name()
            ));
            cx.notify();
            return;
        }
        let Some(chat) = self
            .chats
            .tasks
            .get(slug)
            .filter(|c| c.generation == generation)
        else {
            return;
        };
        let Some(entry) = chat.entries.get(index) else {
            return;
        };
        let (context_slice, prefill_draft) = match entry {
            Entry::Message(RoleInChat::User, _, text, _) => (&chat.entries[..index], text.clone()),
            Entry::Message(RoleInChat::Agent, ..) => (&chat.entries[..=index], String::new()),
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
        self.chats.popup.close();
        match item.action {
            PopupAction::Insert(replacement) => {
                let current = self.chats.input.read(cx).value().to_string();
                let start = trigger.range.start.min(current.len());
                let end = trigger.range.end.min(current.len());
                if !current.is_char_boundary(start) || !current.is_char_boundary(end) {
                    return;
                }
                let mut next = String::with_capacity(current.len() + replacement.len());
                next.push_str(&current[..start]);
                next.push_str(&replacement);
                next.push_str(&current[end..]);
                let cursor_offset = start + replacement.len();
                let position = composer::byte_offset_to_position(&next, cursor_offset);
                self.chats.input.update(cx, |input, cx| {
                    input.replace_all(next, w, cx);
                    input.set_cursor_position(position, w, cx);
                });
            }
            PopupAction::Local(cmd) => {
                let current = self.chats.input.read(cx).value().to_string();
                let start = trigger.range.start.min(current.len());
                let end = trigger.range.end.min(current.len());
                if current.is_char_boundary(start) && current.is_char_boundary(end) {
                    let mut next = String::with_capacity(current.len());
                    next.push_str(&current[..start]);
                    next.push_str(&current[end..]);
                    let position = composer::byte_offset_to_position(&next, start);
                    self.chats.input.update(cx, |input, cx| {
                        input.set_value(next, w, cx);
                        input.set_cursor_position(position, w, cx);
                    });
                }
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

    fn render_composer_popup(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let trigger = self.chats.popup.trigger.as_ref()?;
        let items = self.composer_popup_items(task, chat);
        let selected = if items.is_empty() {
            0
        } else {
            self.chats.popup.selected.min(items.len() - 1)
        };
        let surfaces = Surfaces::new(cx);
        let loading = self.chats.file_index_loading.is_some() && items.is_empty();
        Some(
            col()
                .id("composer-trigger-popup")
                .role(Role::List)
                .aria_label(trigger.kind.title())
                .flex_shrink_0()
                .rounded_xl()
                .bg(surfaces.card)
                .border_1()
                .border_color(cx.theme().border)
                .p_1p5()
                .gap_1()
                .child(
                    row()
                        .h(px(22.))
                        .px_1p5()
                        .justify_between()
                        .child(hint(trigger.kind.title(), cx))
                        .child(hint("↑↓ 选择 · Enter/Tab 确认 · Esc 关闭", cx)),
                )
                .child(if items.is_empty() {
                    div()
                        .px_2()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(if loading {
                            "正在扫描工作区文件…"
                        } else {
                            "没有匹配项"
                        })
                        .into_any_element()
                } else {
                    scroll_edges::VerticalScroll::new(
                        col().id("composer-trigger-list").gap(px(2.)).children(
                            items.into_iter().enumerate().map(|(index, item)| {
                                let active = index == selected;
                                let click_item = item.clone();
                                let item_tip = if item.detail.trim().is_empty() {
                                    item.label.clone()
                                } else {
                                    format!("{} · {}", item.label, item.detail)
                                };
                                row()
                                    .id(("composer-trigger-item", index))
                                    .role(Role::Button)
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(item_tip.clone()).build(w, cx)
                                    })
                                    .h(px(32.))
                                    .px_2()
                                    .gap_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if active {
                                        surfaces.accent_edge
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .cursor_pointer()
                                    .bg(if active {
                                        surfaces.tint
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .when(!active, |d| d.hover(|s| s.bg(cx.theme().secondary)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |s, _, w, cx| {
                                            s.apply_popup_item(click_item.clone(), w, cx);
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(Icon::new(item.icon).small().text_color(if active {
                                        cx.theme().ring
                                    } else {
                                        cx.theme().muted_foreground
                                    }))
                                    .child(
                                        div()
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
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_sm()
                                                .bg(cx.theme().foreground.opacity(0.07))
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(badge),
                                        )
                                    })
                            }),
                        ),
                    )
                    .track_scroll(&self.chats.popup_scroll)
                    .max_h(px(230.))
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

fn is_latest_agent_message(entries: &[Entry], index: usize) -> bool {
    if !matches!(
        entries.get(index),
        Some(Entry::Message(RoleInChat::Agent, ..))
    ) {
        return false;
    }
    !entries.get(index + 1..).unwrap_or(&[]).iter().any(|entry| {
        matches!(
            entry,
            Entry::Message(RoleInChat::User | RoleInChat::Agent, ..)
        )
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
        store::{Checkout, Store},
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
            true,
        )?;
        store.create_session(
            &ws0,
            "s-later".into(),
            "图片粘贴".into(),
            Agent::CodexChat,
            false,
        )?;
        store.create_session(
            &ws0,
            "s-early".into(),
            "侧栏交互".into(),
            Agent::CodexChat,
            false,
        )?;

        store.create_workspace(p, "会话恢复".into(), Checkout::Project)?;
        let ws1 = store.library.workspace().unwrap().id.clone();
        store.create_session(
            &ws1,
            "r-early".into(),
            "历史回放".into(),
            Agent::CodexChat,
            false,
        )?;
        store.create_session(
            &ws1,
            "r-later".into(),
            "缓存校验".into(),
            Agent::CodexChat,
            false,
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
            is_latest_agent_message,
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
        assert!(!is_latest_agent_message(&entries, 1));
        assert!(is_latest_agent_message(&entries, 3));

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
                workspace_id: "workspace".into(),
                sender: None,
                pending: VecDeque::from([ConfigPair {
                    key: "TEST-PROVIDER".into(),
                    value: "fast".into(),
                }]),
                reply,
                first_message_id: None,
                from_new: true,
            }),
            ..Chat::default()
        };
        chat.enqueue_defaults(Agent::AntigravityChat, &defaults, false);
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
            })
            .unwrap();
        let slug = "bot-origin";
        store
            .run_global_bot(&workspace_id, bot_id, slug.into(), true)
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
                    .queue_first_prompt(&slug, "第二条消息".into())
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
}
