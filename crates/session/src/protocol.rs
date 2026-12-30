use crate::{
    attachment::Attachments,
    question::{Answer, Question},
};
use agent_client_protocol::v1::schema::{
    PermissionOptionId, RequestPermissionRequest, SessionConfigId, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigValueId, SessionId, SessionUpdate, StopReason,
};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionSelection {
    pub skills: std::collections::BTreeSet<String>,
    pub mcp_servers: std::collections::BTreeSet<String>,
    pub tools: std::collections::BTreeSet<String>,
}

impl ExtensionSelection {
    pub fn count(&self) -> usize {
        self.skills.len() + self.mcp_servers.len() + self.tools.len()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedSession {
    pub id: SessionId,
    pub cwd: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Restore {
    Unavailable,
    Load,
    Resume,
}

#[derive(Serialize, Deserialize)]
pub enum Input {
    Extensions(ExtensionSelection),
    Prompt(String, Attachments),
    Steer {
        entry: usize,
        text: String,
        attachments: Attachments,
    },
    SetConfig(
        SessionConfigId,
        SessionConfigValueId,
        SessionConfigOptionCategory,
    ),
    Cancel,
    Decide(Uuid, PermissionOptionId),
    Answer(Uuid, Answer),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenBreakdown {
    pub total: u64,
    pub input: u64,
    pub cached_input: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub context_used: Option<u64>,
    pub context_size: Option<u64>,
    pub total: Option<TokenBreakdown>,
    pub last: Option<TokenBreakdown>,
    pub cost_amount: Option<f64>,
    pub cost_currency: Option<String>,
    /// Set when a `/compact` turn completed without reporting post-compaction
    /// context usage (for example, AGY ACP reports the summarization call's own
    /// input + output tokens during `/compact` instead of the compacted window).
    /// Cleared automatically when a subsequent non-compaction usage update arrives.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_compact_refresh: bool,
}

impl ContextUsage {
    pub fn mark_compacted_pending_refresh(&mut self) {
        self.context_used = None;
        self.pending_compact_refresh = true;
    }

    pub fn merge(&mut self, next: Self) {
        if next.pending_compact_refresh && next.context_used.is_none() {
            self.context_used = None;
            self.pending_compact_refresh = true;
        } else if let Some(used) = next.context_used {
            self.context_used = Some(used);
            self.pending_compact_refresh = false;
        }
        if let Some(size) = next.context_size {
            self.context_size = Some(size);
        }
        if let Some(total) = next.total {
            self.total = Some(total);
        }
        if let Some(last) = next.last {
            self.last = Some(last);
        }
        if let Some(amount) = next.cost_amount {
            self.cost_amount = Some(amount);
        }
        if let Some(currency) = next.cost_currency {
            self.cost_currency = Some(currency);
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum Event {
    HistoryLoaded,
    InjectedPrompt(String),
    Ready(SavedSession, Restore, Option<Vec<SessionConfigOption>>),
    HistoryReply {
        id: String,
        completed_at: Option<chrono::DateTime<chrono::Utc>>,
        elapsed: Option<Duration>,
    },
    ConfigSet(Result<Vec<SessionConfigOption>, String>),
    SteerResult(usize, Result<(), String>),
    Update(Box<SessionUpdate>),
    Usage(ContextUsage),
    Permission(Uuid, Box<RequestPermissionRequest>),
    PermissionClosed(Uuid),
    Question(Uuid, Question),
    QuestionClosed(Uuid),
    End(StopReason),
    PromptError(String),
    Disconnected(String),
    SteeringSupported(bool),
}
