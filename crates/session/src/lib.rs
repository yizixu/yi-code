//! Session commands, worker events, message queues and receipts shared by frontend hosts.
pub mod agent;
pub mod attachment;
mod error;
pub mod i18n;
mod outcome;
mod protocol;
pub mod question;
mod queue;
mod replies;
pub mod schedule;
mod state;
pub mod storage;
pub mod watch;
pub mod worker;

pub use error::{CommandError, ErrorCode};
pub use outcome::{ReplyOutcome, network_interruption};
pub use protocol::{
    ContextUsage, Event, ExtensionSelection, Input, Restore, SavedSession, TokenBreakdown,
};
pub use queue::{
    Batch, CallbackRequest, Completion, Dispatch, MessageQueues, QueuedMessage, TaskState,
};
pub use replies::MessageReplies;
pub use state::{Permission, Phase, Session, SessionStatus};

pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s.to_owned()
    }
}
