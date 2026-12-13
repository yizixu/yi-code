use super::*;
use crate::{
    acp,
    attachment::Attachments,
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
mod links;
mod questions;
mod queue;
mod replies;
mod transcript;
use attachments::{AttachmentSource, DraftAttachment};
use composer::{LocalCommand, PopupAction, PopupItem, PopupState, WorkspaceEntry};
use replies::{MessageReplies, ReplyOutcome};
use transcript::{Entry, MessageDetails, ReplyKeys, RoleInChat, SteerStatus, Tool, Transcript};

const APPROVAL_MAX_HEIGHT: f32 = 210.;

#[derive(Clone)]
pub(super) enum ChatAction {
    Open(String),
    Send(String, Uuid),
    AddAttachments(String, Uuid),
    Queued(Uuid, Uuid, QueuedAction),
    ResumeQueue(Uuid),
    SetConfig(String, Uuid, SessionConfigId, SessionConfigValueId),
    Cancel(String, Uuid),
    Decide(String, Uuid, Uuid, PermissionOptionId),
    SelectAnswer(String, Uuid, Uuid, usize, usize),
    SubmitAnswer(String, Uuid, Uuid, bool),
    ScrollToBottom(String),
    ToggleActivity(Uuid, usize, bool),
    ToggleThought(Uuid, usize),
    ToggleTool(Uuid, ToolCallId),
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

    pub(super) fn needs_attention(self) -> bool {
        self < Self::Ready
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
    phase: Phase,
    entries: Vec<Entry>,
    activity_expanded: HashMap<usize, bool>,
    active_turn: Option<ActiveTurn>,
    message_replies: MessageReplies,
    tools: HashMap<ToolCallId, Tool>,
    permissions: Vec<Permission>,
    questions: VecDeque<questions::QuestionCard>,
    queue_error: Option<String>,
    reply_timings: Option<ReplyTimings>,
    reply_keys: ReplyKeys,
    timing_error: Option<String>,
    draft: String,
    draft_attachments: Vec<DraftAttachment>,
    attachment_import: Option<Uuid>,
    attachment_error: Option<String>,
    available_commands: Vec<AvailableCommand>,
    transcript: Transcript,
    reading: ReadingState,
    unread_completion: bool,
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
        steer: Option<SteerStatus>,
    ) {
        self.entries.push(Entry::Message(
            RoleInChat::User,
            None,
            text,
            Some(MessageDetails {
                ended_at: Some(chrono::Local::now()),
                elapsed: None,
                steer,
                images,
            }),
        ));
    }

    fn start_prompt(
        &mut self,
        text: String,
        attachments: Attachments,
        previews: Vec<Arc<RenderImage>>,
        message_id: Option<Uuid>,
    ) -> bool {
        let display = attachments.prompt_text(&text).into_owned();
        if !self.send(acp::Input::Prompt(text, attachments)) {
            return false;
        }
        self.phase = Phase::Prompting;
        self.error = None;
        self.add_user_message(display, previews, None);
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
                self.add_user_message(text, previews, Some(SteerStatus::Pending));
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
                Some(Entry::Tools { .. }) => "正在处理工具调用…",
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
        match update {
            SessionUpdate::UserMessageChunk(chunk) => self.message(
                RoleInChat::User,
                chunk.message_id.map(|id| id.0.to_string()),
                yi_code::cli::user_text(&content(chunk.content)).to_owned(),
            ),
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
    queues: Result<MessageQueues, String>,
    reply_timing_dir: Option<PathBuf>,
    attachment_dir: PathBuf,
    provider_configs: HashMap<Agent, serde_json::Value>,
    popup: PopupState,
    file_index_dir: Option<PathBuf>,
    file_index: Vec<WorkspaceEntry>,
    file_index_loading: Option<PathBuf>,
}

impl Chats {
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

    pub(super) fn session_id(&self, task: &Conversation) -> Option<String> {
        self.tasks
            .get(&task.slug)
            .and_then(|chat| chat.session.as_ref())
            .or(task.acp.as_ref())
            .map(|session| session.id.0.to_string())
    }

    pub(super) fn queue_first_prompt(&mut self, slug: &str, text: String) -> anyhow::Result<Uuid> {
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
                attachments: Attachments::default(),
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
                .placeholder(format!(
                    "输入消息（@ 文件 · # 上下文 · / 命令），{}",
                    send_key.newline_hint()
                ))
        });
        cx.subscribe_in(&input, w, |s, _, event, w, cx| {
            match event {
                InputEvent::Change => {
                    s.sync_composer_popup(cx);
                }
                InputEvent::PressEnter {
                    shift: false,
                    secondary: false,
                } => {
                    if s.chats.popup.is_open() {
                        s.apply_selected_popup_item(w, cx);
                    } else if s.settings.general.send_key == SendKey::Enter {
                        s.send_chat_input(w, cx);
                    }
                }
                _ => {}
            }
            cx.notify();
        })
        .detach();
        Self {
            input,
            tasks: HashMap::new(),
            queues,
            reply_timing_dir,
            attachment_dir,
            provider_configs: HashMap::new(),
            popup: PopupState::default(),
            file_index_dir: None,
            file_index: Vec::new(),
            file_index_loading: None,
        }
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
            input.set_placeholder(
                format!(
                    "输入消息（@ 文件 · # 上下文 · / 命令），{}",
                    send_key.newline_hint()
                ),
                w,
                cx,
            );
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
        if chat.is_some_and(|chat| chat.unread_completion) {
            return SessionStatus::Unread;
        }
        if chat.is_some_and(|chat| chat.phase != Phase::Offline) {
            SessionStatus::Ready
        } else {
            SessionStatus::Offline
        }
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
                self.drive_cli_job(slug);
                if let Some(chat) = self.tasks.get_mut(slug) {
                    if chat.send_on_connect(&mut self.queues, slug) {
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
            self.chats.tasks.entry(previous).or_default().draft =
                self.chats.input.read(cx).value().to_string();
        }
        if let Some(next) = &next {
            let chat = self.chats.tasks.entry(next.clone()).or_default();
            chat.unread_completion = false;
            let draft = chat.draft.as_str();
            self.chats
                .input
                .update(cx, |i, cx| i.set_value(draft, w, cx));
        }
        self.chats.popup.close();
        next.is_some()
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
        let host = self
            .cli_dir
            .as_ref()
            .and_then(|dir| yi_code::cli::HostContext::new(dir, &workspace.id, &slug));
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
        chat.entries.clear();
        chat.activity_expanded.clear();
        chat.active_turn = None;
        chat.reply_keys = ReplyKeys::default();
        chat.reply_timings = None;
        chat.timing_error = None;
        chat.tools.clear();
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
        let Some(task) = task(&self.view) else {
            return;
        };
        if self.form.is_some()
            || (self.pending_command.is_some() && !matches!(action, ChatAction::ScrollToBottom(_)))
        {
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
                if chat.start_prompt(text.clone(), attachments, previews, None) {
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
                    } else {
                        None
                    };
                    if (is_draft || next_title.is_some())
                        && let Some(tx) = &self.tx
                    {
                        let _ = tx.send(Command::CommitDraft(slug, next_title));
                    }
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
        match event {
            acp::Event::HistoryLoaded => {
                if chat.phase != Phase::Connecting || chat.entries.is_empty() {
                    return;
                }
                chat.phase = Phase::LoadingConfig;
            }
            acp::Event::Ready(session, restore, config) => {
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
                    if task.agent == Agent::AntigravityChat {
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
                if restore == acp::Restore::Unavailable
                    || task.and_then(|task| task.acp.as_ref()) == Some(&session)
                {
                    chat.phase = Phase::Idle;
                    chat.restore_mode(task.and_then(|task| task.permission_mode.as_ref()));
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
                        images: Vec::new(),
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
                                let message =
                                    "运行时未确认所选权限模式，请检查当前模式。".to_owned();
                                chat.error = Some(message.clone());
                                cli_error = Some(message);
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
                                } else {
                                    let message = "权限模式已切换，但无法保存。".to_owned();
                                    chat.error = Some(message.clone());
                                    cli_error = Some(message);
                                }
                            }
                        }
                    }
                    Err(error) => {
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
            acp::Event::Permission(token, request) => {
                if chat.phase == Phase::Prompting {
                    chat.permissions.push(Permission { token, request });
                }
            }
            acp::Event::PermissionClosed(token) => chat.permissions.retain(|p| p.token != token),
            acp::Event::Question(token, question) => {
                if chat.phase == Phase::Prompting {
                    chat.questions
                        .push_back(questions::QuestionCard::new(token, question, w, cx));
                } else {
                    chat.send(acp::Input::Answer(token, Answer::Cancel));
                }
            }
            acp::Event::QuestionClosed(token) => chat.questions.retain(|card| card.token != token),
            acp::Event::End(reason) if chat.active_turn.is_some() => {
                let advance_queue = chat.phase != Phase::Cancelling
                    && !matches!(reason, StopReason::Cancelled | StopReason::Refusal);
                if !selected && advance_queue && reason == StopReason::EndTurn {
                    chat.unread_completion = true;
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
        if let (Some(agent), Some(snapshot)) = (agent, cached_snapshot) {
            self.chats.cache_provider_config(agent, snapshot);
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
        cx.notify();
    }

    pub(super) fn render_chat(
        &self,
        task: &Conversation,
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
                s.transcript_row(&s.chats.tasks[&slug], index, window, cx)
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
                .w(px(46.))
                .h(px(32.))
                .rounded(px(8.))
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
        let location = self.view.work_dir.as_deref().map_or(String::new(), |dir| {
            dunce::simplified(dir).display().to_string()
        });
        let branch_label = if self.is_processing() {
            "处理中…"
        } else if !self.view.branch.is_empty() {
            &self.view.branch
        } else {
            "本地"
        };
        let branch_tip = if self
            .view
            .library
            .workspace()
            .is_some_and(|w| w.worktree.is_some())
        {
            format!("Worktree · {branch_label}\n{location}")
        } else {
            format!("{branch_label}\n{location}")
        };
        let branch_name = SharedString::from(format!("当前分支 · {branch_label}"));
        let branch_info = row()
            .id("workspace-branch")
            .role(Role::Label)
            .aria_label(branch_name.clone())
            .aria_value(branch_name)
            .min_w_0()
            .max_w(px(190.))
            .h(px(24.))
            .px_1p5()
            .gap_1()
            .text_sm()
            .text_color(cx.theme().foreground)
            .tooltip(move |w, cx| Tooltip::new(branch_tip.clone()).build(w, cx))
            .child(Icon::new(gpui::assets::IconName::GitBranch).small())
            .child(div().min_w_0().truncate().child(branch_label.to_owned()));
        let surfaces = Surfaces::new(cx);
        let popup_panel = if *phase != Phase::Offline && input_enabled {
            self.render_composer_popup(task, chat, cx)
        } else {
            None
        };
        let composer = col()
            .id("chat-composer")
            .flex_shrink_0()
            .px_2()
            .py_2()
            .gap_1p5()
            .rounded_xl()
            .bg(surfaces.card)
            .border_1()
            .border_color(if self.chats.input.focus_handle(cx).is_focused(window) {
                cx.theme().ring
            } else {
                cx.theme().border
            })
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
            .when_some(chat.filter(|_| *phase != Phase::Offline), |d, chat| {
                d.when(!chat.draft_attachments.is_empty(), |d| {
                    d.child(
                        row()
                            .id("draft-attachments")
                            .role(Role::Group)
                            .aria_label("待发附件")
                            .flex_wrap()
                            .gap_1p5()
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
                    div()
                        .key_context("YiChatInput")
                        .capture_action(cx.listener(
                            |s, _: &gpui::component::input::Paste, _, cx| {
                                if s.paste_chat_attachments(cx) {
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .capture_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                            s.handle_chat_input_key(event, w, cx);
                        }))
                        .on_action(cx.listener(|s, _: &SendChat, w, cx| {
                            if s.chats.popup.is_open() {
                                s.apply_selected_popup_item(w, cx);
                            } else if s.settings.general.send_key == SendKey::ControlEnter {
                                s.send_chat_input(w, cx);
                            }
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
                                        .size(px(28.))
                                        .rounded_md()
                                        .accessibility_label("添加附件")
                                        .tooltip("添加附件 · 支持多选、拖入、Ctrl+V")
                                        .disabled(
                                            !input_enabled || chat.attachment_import.is_some(),
                                        )
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(Click::Chat(action.clone()), w, cx)
                                        })),
                                )
                            })
                            .child(self.model_selector(task, chat, send_ready, cx))
                            .when_some(
                                self.thought_selector(task, chat, send_ready, cx),
                                |d, el| d.child(el),
                            )
                            .when_some(self.speed_selector(task, chat, send_ready, cx), |d, el| {
                                d.child(el)
                            })
                            .when_some(self.mode_selector(task, chat, send_ready, cx), |d, el| {
                                d.child(el)
                            })
                            .when(self.view.is_git, |d| d.child(branch_info)),
                    )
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
        let hero_h = 136.0_f32;
        let show_hero = landing || exiting_landing;
        col()
            .key_context("YiChat")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(transcript_viewport(
                transcript,
                visible_chat,
                task,
                window,
                cx,
            ))
            .when_some(chat.and_then(|chat| chat.error.as_ref()), |d, error| {
                d.child(
                    chat_column()
                        .py_2()
                        .child(error_message("acp-error", error, cx)),
                )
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
                let agent_capsule = segment_group(cx).children(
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
                let hero = chat_column()
                    .pb_3p5()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .size(px(38.))
                            .rounded_xl()
                            .bg(Surfaces::new(cx).card)
                            .border_1()
                            .border_color(cx.theme().border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(agent_icon(task.agent, cx).with_size(px(19.))),
                    )
                    .child(
                        div()
                            .text_size(rems(1.3125))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child("有什么可以帮你？"),
                    )
                    .child(
                        row()
                            .mt_1()
                            .gap_2p5()
                            .flex_wrap()
                            .justify_center()
                            .child(agent_capsule),
                    );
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
            .icon(IconName::Cpu)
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
    col().w_full().max_w(px(752.)).mx_auto().px_4()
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

fn content(block: ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.text,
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
    fn handle_chat_input_key(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        if !self.chats.popup.is_open() {
            return;
        }
        let Some(task) = task(&self.view).cloned() else {
            self.chats.popup.close();
            return;
        };
        let items = self.composer_popup_items(&task, self.chats.tasks.get(&task.slug));
        if ks.key == "escape" {
            let (text, cursor) = {
                let input = self.chats.input.read(cx);
                (input.value().to_string(), input.cursor())
            };
            self.chats.popup.dismiss(&text, cursor);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if items.is_empty() {
            return;
        }
        match ks.key.as_str() {
            "up" if !ks.modifiers.control && !ks.modifiers.alt => {
                let len = items.len();
                self.chats.popup.selected = if self.chats.popup.selected == 0 {
                    len - 1
                } else {
                    self.chats.popup.selected - 1
                };
                cx.stop_propagation();
                cx.notify();
            }
            "down" if !ks.modifiers.control && !ks.modifiers.alt => {
                let len = items.len();
                self.chats.popup.selected = (self.chats.popup.selected + 1) % len;
                cx.stop_propagation();
                cx.notify();
            }
            "tab" if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.shift => {
                let idx = self.chats.popup.selected.min(items.len() - 1);
                self.apply_popup_item(items[idx].clone(), w, cx);
                cx.stop_propagation();
            }
            "enter" if !ks.modifiers.shift && !ks.modifiers.control && !ks.modifiers.alt => {
                let idx = self.chats.popup.selected.min(items.len() - 1);
                self.apply_popup_item(items[idx].clone(), w, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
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
        let bots = workspace.map_or(&[][..], |ws| ws.bots.as_slice());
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

    fn apply_selected_popup_item(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = task(&self.view).cloned() else {
            self.chats.popup.close();
            return;
        };
        let items = self.composer_popup_items(&task, self.chats.tasks.get(&task.slug));
        if items.is_empty() {
            self.chats.popup.close();
            return;
        }
        let idx = self.chats.popup.selected.min(items.len() - 1);
        self.apply_popup_item(items[idx].clone(), w, cx);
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
                                row()
                                    .id(("composer-trigger-item", index))
                                    .role(Role::Button)
                                    .h(px(32.))
                                    .px_2()
                                    .gap_2()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(if active {
                                        cx.theme().secondary
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .hover(|s| s.bg(cx.theme().secondary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |s, _, w, cx| {
                                            s.apply_popup_item(click_item.clone(), w, cx);
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(
                                        Icon::new(item.icon)
                                            .small()
                                            .text_color(cx.theme().muted_foreground),
                                    )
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
                    .max_h(px(230.))
                    .into_any_element()
                }),
        )
    }
}
