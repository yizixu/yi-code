use yi_session::{agent, question, schedule};
pub use yi_session::{i18n, tf};

pub mod acp;
#[cfg_attr(target_os = "macos", path = "antigravity_macos.rs")]
pub mod antigravity;
pub mod attachment;
pub mod bot_avatar;
pub mod bot_commands;
pub mod cli;
pub mod codex_chat;
pub mod collaboration;
pub mod command;
pub mod extensions;
pub mod flowchart;
pub mod git;
pub mod group_history;
pub mod headless;
pub mod memory;
mod pi_chat;
pub mod provider_commands;
pub mod schedule_commands;
pub mod session_archive;
pub mod session_commands;
pub mod session_config;
pub mod session_messages;
pub mod session_settings;
pub mod skills;
pub mod store;
pub mod workspace;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
