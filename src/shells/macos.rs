use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use yi_session::i18n::t;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalShell {
    #[default]
    Auto,
    Zsh,
    Bash,
    Pwsh,
}

impl TerminalShell {
    pub const DETECTABLE: [Self; 3] = [Self::Zsh, Self::Bash, Self::Pwsh];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => t("Auto (prefer zsh)", "自动（优先 zsh）"),
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Pwsh => "PowerShell 7",
        }
    }
    pub fn tab_title(self) -> &'static str {
        self.label()
    }
    pub fn args(self) -> &'static [&'static str] {
        if self == Self::Pwsh {
            &["-NoLogo"]
        } else {
            &["-l"]
        }
    }
    pub fn env(self) -> &'static [(&'static str, &'static str)] {
        &[("TERM", "xterm-256color")]
    }
    pub fn locate(self) -> Option<PathBuf> {
        match self {
            Self::Auto => None,
            Self::Pwsh => crate::command::executable("pwsh").ok(),
            Self::Zsh => Some("/bin/zsh".into()),
            Self::Bash => Some("/bin/bash".into()),
        }
    }
}
