use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Agent {
    CodexChat,
    AntigravityChat,
}

impl Agent {
    pub const ALL: [Self; 2] = [Self::AntigravityChat, Self::CodexChat];

    pub fn name(self) -> &'static str {
        match self {
            Self::CodexChat => "Codex",
            Self::AntigravityChat => "Antigravity",
        }
    }
}
