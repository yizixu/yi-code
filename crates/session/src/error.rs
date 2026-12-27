use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    WorkspaceNotFound,
    SessionNotFound,
    HistoryNotLoaded,
    HistoryLoading,
    StaleTurn,
    Conflict,
    Forbidden,
    ProviderUnavailable,
    Busy,
    Unsupported,
    Rejected,
    Disconnected,
    Timeout,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CommandError {
    pub code: ErrorCode,
    pub error: String,
}

impl ErrorCode {
    pub fn message(self, message: impl Into<String>) -> CommandError {
        CommandError {
            code: self,
            error: message.into(),
        }
    }
}

impl CommandError {
    pub fn from_error(error: &anyhow::Error) -> Self {
        let code = error
            .downcast_ref::<Self>()
            .map_or(ErrorCode::Rejected, |failure| failure.code);
        code.message(format!("{error:#}"))
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.error)
    }
}

impl std::error::Error for CommandError {}
