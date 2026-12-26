use serde::{Deserialize, Serialize};

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Agent {
    CodexChat,
    AntigravityChat,
    OpenCodeChat,
    CodeBuddyChat,
    PiChat,
}

impl Agent {
    pub const ALL: [Self; 5] = [
        Self::AntigravityChat,
        Self::CodexChat,
        Self::OpenCodeChat,
        Self::CodeBuddyChat,
        Self::PiChat,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::CodexChat => "Codex",
            Self::AntigravityChat => "Antigravity",
            Self::OpenCodeChat => "OpenCode",
            Self::CodeBuddyChat => "CodeBuddy",
            Self::PiChat => "Pi",
        }
    }

    pub fn supports_quota(self) -> bool {
        matches!(
            self,
            Self::AntigravityChat | Self::CodexChat | Self::OpenCodeChat
        )
    }

    pub fn uses_browser_login(self) -> bool {
        matches!(self, Self::AntigravityChat | Self::CodexChat)
    }

    pub fn supports_builtin_steer(self) -> bool {
        matches!(self, Self::AntigravityChat | Self::CodexChat | Self::PiChat)
    }
}
