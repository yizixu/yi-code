use serde::{Deserialize, Serialize};

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Agent {
    CodexChat,
    AntigravityChat,
    OpenCodeChat,
    CodeBuddyChat,
}

impl Agent {
    pub const ALL: [Self; 4] = [
        Self::AntigravityChat,
        Self::CodexChat,
        Self::OpenCodeChat,
        Self::CodeBuddyChat,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::CodexChat => "Codex",
            Self::AntigravityChat => "Antigravity",
            Self::OpenCodeChat => "OpenCode",
            Self::CodeBuddyChat => "CodeBuddy",
        }
    }

    pub fn supports_quota(self) -> bool {
        matches!(self, Self::AntigravityChat | Self::CodexChat)
    }
}
