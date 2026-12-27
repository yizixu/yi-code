use crate::ErrorCode;
use crate::i18n::t;
use crate::{
    Input, MessageReplies, ReplyOutcome,
    question::{Answer, Question},
};
use agent_client_protocol::v1::schema::RequestPermissionRequest;
use anyhow::Result;
use std::{collections::VecDeque, sync::Arc};
use uuid::Uuid;

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Phase {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SessionStatus {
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

impl Phase {
    pub fn is_opening(&self) -> bool {
        matches!(self, Self::Connecting | Self::LoadingConfig | Self::Saving)
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Prompting | Self::Cancelling)
    }

    pub fn accepts_input(&self) -> bool {
        *self == Self::Idle || self.is_running()
    }

    pub fn accepts_draft(&self) -> bool {
        *self != Self::Offline
    }
}

pub struct Permission {
    pub token: Uuid,
    pub request: Box<RequestPermissionRequest>,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "awaiting_approval",
            Self::Question => "awaiting_answer",
            Self::Failed => "failed",
            Self::Running => "running",
            Self::Connecting => "connecting",
            Self::Queued => "queued",
            Self::Unread => "unread",
            Self::Ready => "ready",
            Self::Offline => "offline",
        }
    }
}

#[derive(Default)]
pub struct Session {
    pub phase: Phase,
    pub replies: MessageReplies,
    pub(crate) worker: Option<crate::worker::Connection>,
    pub(crate) replay_phase: Phase,
    permissions: Vec<Permission>,
    questions: VecDeque<(Uuid, Arc<Question>)>,
    active_messages: Vec<Uuid>,
}

impl Session {
    pub fn new(phase: Phase) -> Self {
        Self {
            phase,
            ..Self::default()
        }
    }

    pub fn check_cancel(&self, message: Option<Uuid>) -> Result<()> {
        anyhow::ensure!(
            self.phase == Phase::Prompting,
            ErrorCode::Conflict.message(t("Session has no active turn", "会话没有正在执行的一轮"))
        );
        anyhow::ensure!(
            message.is_none_or(|id| self.active_messages.contains(&id)),
            ErrorCode::StaleTurn.message(t(
                "Message is no longer in the current turn; please refresh the session",
                "消息已离开当前轮，请刷新会话"
            ))
        );
        Ok(())
    }

    pub fn permissions(&self) -> &[Permission] {
        &self.permissions
    }

    pub fn active_messages(&self) -> &[Uuid] {
        &self.active_messages
    }

    pub fn active_turn_id(&self) -> Option<Uuid> {
        self.active_messages.first().copied()
    }

    pub fn questions(&self) -> &VecDeque<(Uuid, Arc<Question>)> {
        &self.questions
    }

    pub fn request_permission(
        &mut self,
        token: Uuid,
        request: Box<RequestPermissionRequest>,
    ) -> bool {
        if self.phase != Phase::Prompting || self.permissions.iter().any(|p| p.token == token) {
            return false;
        }
        self.permissions.push(Permission { token, request });
        true
    }

    pub fn close_permission(&mut self, token: Uuid) {
        self.permissions.retain(|p| p.token != token);
    }

    pub fn ask(&mut self, token: Uuid, question: Question) -> Option<Arc<Question>> {
        if self.phase != Phase::Prompting {
            return None;
        }
        if let Some((_, existing)) = self.questions.iter().find(|(id, _)| *id == token) {
            return Some(existing.clone());
        }
        let question = Arc::new(question);
        self.questions.push_back((token, question.clone()));
        Some(question)
    }

    pub fn close_question(&mut self, token: Uuid) {
        self.questions.retain(|(id, _)| *id != token);
    }

    fn waiting(&self) -> Option<SessionStatus> {
        if !self.permissions.is_empty() {
            Some(SessionStatus::Approval)
        } else if !self.questions.is_empty() {
            Some(SessionStatus::Question)
        } else {
            None
        }
    }

    pub fn can_steer(&self) -> bool {
        self.phase == Phase::Prompting && self.waiting().is_none()
    }

    pub fn can_receive_notification(&self) -> bool {
        self.phase == Phase::Idle
            && self.active_messages.is_empty()
            && self.waiting().is_none()
            && !self.replies.has_pending_steers()
    }

    pub fn status(&self, queued: bool, unread_error: bool, unread_reply: bool) -> SessionStatus {
        if let Some(status) = self.waiting() {
            status
        } else if self.phase.is_running() {
            SessionStatus::Running
        } else if self.phase.is_opening() {
            SessionStatus::Connecting
        } else if unread_error {
            SessionStatus::Failed
        } else if queued {
            SessionStatus::Queued
        } else if unread_reply {
            SessionStatus::Unread
        } else if self.phase == Phase::Offline {
            SessionStatus::Offline
        } else {
            SessionStatus::Ready
        }
    }

    pub fn reply_status(&self, slug: &str, id: Uuid) -> Option<serde_json::Value> {
        let waiting = if self.phase == Phase::Prompting && self.active_messages.contains(&id) {
            self.waiting().map(SessionStatus::as_str)
        } else {
            None
        };
        self.replies.status(slug, id, waiting)
    }

    /// False means the command was stale. Only accepted commands change the session.
    pub fn submit(
        &mut self,
        input: Input,
        message: Option<Uuid>,
        send: impl FnOnce(Input) -> Result<()>,
    ) -> Result<bool> {
        match input {
            Input::Prompt(..) if self.phase == Phase::Idle => {
                send(input)?;
                self.phase = Phase::Prompting;
                if let Some(id) = message {
                    self.record_message(id, None);
                }
            }
            Input::Steer { entry, .. } if self.can_steer() => {
                send(input)?;
                if let Some(id) = message {
                    self.record_message(id, Some(entry));
                }
            }
            Input::Cancel if self.phase == Phase::Prompting => {
                send(input)?;
                self.cancelling();
            }
            Input::Decide(token, ref option)
                if self.phase == Phase::Prompting
                    && self.permissions.iter().any(|p| {
                        p.token == token && p.request.options.iter().any(|o| &o.option_id == option)
                    }) =>
            {
                send(input)?;
                self.close_permission(token);
            }
            Input::Answer(token, _)
                if self.phase == Phase::Prompting
                    && self.questions.front().is_some_and(|(id, _)| *id == token) =>
            {
                send(input)?;
                self.questions.pop_front();
            }
            Input::Answer(_, Answer::Cancel) if self.phase != Phase::Prompting => send(input)?,
            Input::SetConfig(..) => send(input)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn record_message(&mut self, id: Uuid, steer_entry: Option<usize>) {
        self.active_messages.push(id);
        self.replies.start(id, steer_entry);
    }

    pub(crate) fn reject_steer(&mut self, entry: usize, error: &str) -> Option<Uuid> {
        let id = self.replies.confirm_steer(entry, Some(error))?;
        // Keep the failure receipt, but the rejected message no longer owns this turn.
        self.active_messages.retain(|&active| active != id);
        Some(id)
    }

    pub fn discard_steer_attempt(&mut self, id: Uuid) {
        self.active_messages.retain(|&active| active != id);
        self.replies.discard_steer_attempt(id);
    }

    pub fn cancelling(&mut self) {
        self.phase = Phase::Cancelling;
        self.permissions.clear();
        self.questions.clear();
    }

    pub fn finish<'a>(
        &mut self,
        replies: impl IntoIterator<Item = &'a str>,
        outcome: ReplyOutcome,
    ) {
        self.permissions.clear();
        self.questions.clear();
        if let ReplyOutcome::Disconnected(error) = &outcome {
            self.replies.disconnect(error);
            self.release();
        } else if self.phase.is_running() {
            self.phase = Phase::Idle;
        }
        self.replies
            .finish(std::mem::take(&mut self.active_messages), replies, outcome);
    }
}
