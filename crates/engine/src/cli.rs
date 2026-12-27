use crate::i18n::t;
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, TimeZone};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

pub mod background;
pub mod ipc;
use ipc::ServerStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::ServerOptions;
pub mod mcp;

#[derive(Parser)]
#[command(name = "yi", version = crate::VERSION, about = "Control the local yi-code workbench and background sessions")]
pub struct Arguments {
    /// Application data directory (defaults to YI_CODE_DATA_DIR, adjacent data/ directory, or system app data directory)
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,
    /// Output machine-readable JSON response
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Command {
    /// Start the standalone session engine and handle local requests
    Serve,
    /// Start the yi-code MCP server over stdio
    Mcp,
    /// List, read, install, export, or remove workbench skills
    Skill {
        #[command(subcommand)]
        action: Skill,
    },
    /// Show the currently selected project, workspace, and session
    Status,
    /// Show projects, workspaces, providers, and available model catalog
    Catalog {
        /// Force re-probing supported provider model catalogs
        #[arg(long)]
        refresh: bool,
    },
    /// Refresh the current workspace and its Git status
    Refresh,
    /// Show the injected session and workspace IDs
    Whoami,
    /// View or add projects
    Project {
        #[command(subcommand)]
        action: Project,
    },
    /// Manage workspaces and worktree bindings
    Workspace {
        #[command(subcommand)]
        action: Workspace,
    },
    /// Manage sessions, read messages, or send instructions
    Session {
        #[command(subcommand)]
        action: Session,
    },
    #[command(about = "Manage group chats, read group messages, or send tasks to group members")]
    Group {
        #[command(subcommand)]
        action: Group,
    },
    /// Manage or run global Bots
    Bot {
        #[command(subcommand)]
        action: Bot,
    },
    /// Manage or trigger scheduled tasks
    Schedule {
        #[command(subcommand)]
        action: Schedule,
    },
    /// Read or maintain global, project, and Bot memory
    Memory {
        #[command(subcommand)]
        action: Memory,
    },
    /// Interact with workspace terminals
    Terminal {
        #[command(subcommand)]
        action: Terminal,
    },
    /// Manage or run project shortcut scripts
    Script {
        #[command(subcommand)]
        action: Script,
    },
    /// Inspect or operate on Git changes in a workspace
    Git {
        #[command(subcommand)]
        action: Git,
    },
    /// Inspect or open workspace files
    File {
        #[command(subcommand)]
        action: File,
    },
    /// View or update application settings
    Settings {
        #[command(subcommand)]
        action: Settings,
    },
    /// View or manage providers
    Provider {
        #[command(subcommand)]
        action: Provider,
    },
    /// Control the right-side panels of the current workspace
    Panel {
        #[command(subcommand)]
        action: Panel,
    },
    /// List available editors or open a workspace in an editor
    Editor {
        #[command(subcommand)]
        action: Editor,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Skill {
    #[command(about = "List available skills and when to use them")]
    List,
    #[command(about = "Read the SKILL.md body of a skill")]
    Read { name: String },
    #[command(about = "Install a local .md file or directory containing only SKILL.md")]
    Install { source: PathBuf },
    #[command(about = "Export raw skill markdown to a new file")]
    Export { name: String, destination: PathBuf },
    #[command(about = "Remove a user-installed skill")]
    Remove { name: String },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderName {
    Codex,
    Antigravity,
    Opencode,
    Codebuddy,
    Pi,
}

impl From<ProviderName> for yi_session::agent::Agent {
    fn from(value: ProviderName) -> Self {
        match value {
            ProviderName::Antigravity => Self::AntigravityChat,
            ProviderName::Codex => Self::CodexChat,
            ProviderName::Opencode => Self::OpenCodeChat,
            ProviderName::Codebuddy => Self::CodeBuddyChat,
            ProviderName::Pi => Self::PiChat,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigPair {
    pub key: String,
    pub value: String,
}

pub fn parse_config_pair(input: &str) -> std::result::Result<ConfigPair, String> {
    let (key, value) = input.split_once('=').ok_or_else(|| {
        t(
            "Config option must be in KEY=VALUE format",
            "配置项格式应为 KEY=VALUE",
        )
        .to_owned()
    })?;
    let key = key.trim();
    let value = value.trim();
    if key.is_empty() || value.is_empty() {
        return Err(t(
            "Config option key and value cannot be empty",
            "配置项的键和值均不能为空",
        )
        .to_owned());
    }
    Ok(ConfigPair {
        key: key.to_owned(),
        value: value.to_owned(),
    })
}

fn parse_relative_since(input: &str) -> Option<ChronoDuration> {
    let unit = input.bytes().last()?;
    if !unit.is_ascii_alphabetic() || input.len() < 2 {
        return None;
    }
    let digits = &input[..input.len() - 1];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    if value <= 0 {
        return None;
    }
    let seconds = match unit.to_ascii_lowercase() {
        b'm' => value.checked_mul(60)?,
        b'h' => value.checked_mul(3_600)?,
        b'd' => value.checked_mul(86_400)?,
        b'w' => value.checked_mul(604_800)?,
        _ => return None,
    };
    const MAX_SECONDS: i64 = 3_650 * 86_400; // 10 years
    (seconds <= MAX_SECONDS).then(|| ChronoDuration::seconds(seconds))
}

fn resolve_local_naive(naive: NaiveDateTime) -> Result<DateTime<Local>> {
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .with_context(|| {
            crate::tf!(
                "Failed to convert local time \"{naive}\" to a timezone-aware timestamp",
                "无法将本地时间「{naive}」转换为带时区的时间戳"
            )
        })
}

pub fn parse_since_cutoff(input: &str, now: DateTime<Local>) -> Result<DateTime<Local>> {
    let trimmed = input.trim();
    ensure!(
        !trimmed.is_empty(),
        t(
            "since cannot be empty; use values like 7d, 24h, 2026-12-14, or an RFC3339 timestamp",
            "since 不能为空，可使用如 7d、24h、2026-12-14 或 RFC3339 时间"
        )
    );
    if let Some(duration) = parse_relative_since(trimmed) {
        return Ok(now - duration);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Local));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return resolve_local_naive(naive);
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        && let Some(naive) = date.and_hms_opt(0, 0, 0)
    {
        return resolve_local_naive(naive);
    }
    bail!(crate::tf!(
        "Failed to parse since time \"{trimmed}\"; supported formats: relative duration (e.g. 7d, 24h, 30m, 1w), date (YYYY-MM-DD), local time (YYYY-MM-DD HH:MM), or RFC3339",
        "无法解析 since 时间「{trimmed}」，支持相对时长（如 7d、24h、30m、1w）、日期（YYYY-MM-DD）、本地时间（YYYY-MM-DD HH:MM）或 RFC3339"
    ))
}

pub fn collect_configs(
    model: Option<String>,
    effort: Option<String>,
    speed: Option<String>,
    permission: Option<String>,
    configs: Vec<ConfigPair>,
) -> Vec<ConfigPair> {
    let mut pairs = Vec::with_capacity(configs.len() + 4);
    if let Some(value) = model {
        pairs.push(ConfigPair {
            key: "model".into(),
            value,
        });
    }
    if let Some(value) = effort {
        pairs.push(ConfigPair {
            key: "effort".into(),
            value,
        });
    }
    if let Some(value) = speed {
        pairs.push(ConfigPair {
            key: "speed".into(),
            value,
        });
    }
    if let Some(value) = permission {
        pairs.push(ConfigPair {
            key: "permission".into(),
            value,
        });
    }
    pairs.extend(configs);
    pairs.sort_by_key(|pair| !pair.key.eq_ignore_ascii_case("model"));
    pairs
}

pub fn resolve_config_args(
    args: Vec<String>,
    model: Option<String>,
    effort: Option<String>,
    speed: Option<String>,
    permission: Option<String>,
    configs: Vec<ConfigPair>,
) -> Result<Vec<ConfigPair>> {
    let mut pairs = collect_configs(model, effort, speed, permission, configs);
    if args.len() == 2 && !args[0].contains('=') && !args[1].contains('=') {
        let key = args[0].trim();
        let value = args[1].trim();
        ensure!(
            !key.is_empty() && !value.is_empty(),
            t(
                "Config option key and value cannot be empty",
                "配置项的键和值均不能为空"
            )
        );
        pairs.push(ConfigPair {
            key: key.to_owned(),
            value: value.to_owned(),
        });
    } else {
        for arg in args {
            pairs.push(parse_config_pair(&arg).map_err(anyhow::Error::msg)?);
        }
    }
    ensure!(
        !pairs.is_empty(),
        t(
            "Please provide at least one config option (e.g. KEY VALUE, KEY=VALUE, or --model)",
            "请至少提供一个配置项（如 KEY VALUE、KEY=VALUE 或 --model）"
        )
    );
    pairs.sort_by_key(|pair| !pair.key.eq_ignore_ascii_case("model"));
    Ok(pairs)
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Project {
    /// List projects and their workspaces
    List,
    /// Add a local directory as a project
    Add {
        path: PathBuf,
        /// Custom project name (defaults to directory name)
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Workspace {
    /// List workspaces
    List,
    /// Show details for a workspace
    Show { id: String },
    /// Select the active workspace in the host
    Select { id: String },
    /// Create a workspace in a project directory
    Create {
        project: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long, conflicts_with = "worktree")]
        new_worktree: bool,
        #[arg(long)]
        worktree: Option<PathBuf>,
    },
    /// Rename a workspace or update its worktree binding
    Edit {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, conflicts_with_all = ["worktree", "project_dir"])]
        new_worktree: bool,
        #[arg(long, conflicts_with = "project_dir")]
        worktree: Option<PathBuf>,
        #[arg(long)]
        project_dir: bool,
    },
    /// Delete a workspace record and its sessions
    Delete {
        id: String,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(clap::Args, Default, Serialize, Deserialize)]
pub struct SessionMessage {
    #[arg(long, conflicts_with = "file")]
    pub text: Option<String>,
    /// Read message text from a UTF-8 file
    #[arg(long)]
    #[serde(skip)]
    pub file: Option<PathBuf>,
    /// Attach images or files (repeatable)
    #[arg(long, value_name = "PATH")]
    #[serde(skip)]
    pub attach: Vec<PathBuf>,
    #[arg(skip)]
    pub attachments: yi_session::attachment::Attachments,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Session {
    /// List sessions and their status
    List {
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        archived: bool,
        #[arg(long, help = "List only collaboration panel sessions")]
        side_chat: bool,
        #[arg(
            long,
            value_name = "SESSION_ID",
            help = "List only direct child sessions of the specified parent session"
        )]
        parent: Option<String>,
        #[arg(
            long,
            value_name = "TIME",
            help = "List only sessions active after this time, sorted newest first (e.g. 7d, 24h, 2026-12-14, or RFC3339)"
        )]
        since: Option<String>,
    },
    /// Show session status, model options, pending approvals, and questions
    Show { id: String },
    /// Subscribe to a session on a running host, outputting an initial snapshot then one JSON line per change
    Watch {
        id: String,
        /// Include the same recent history as session read --limit 60
        #[arg(long)]
        history: bool,
    },
    /// Watch the project directory or one workspace's session list
    WatchList {
        #[arg(long)]
        workspace: Option<String>,
        /// Watch archived sessions only
        #[arg(long, requires = "workspace")]
        archived: bool,
    },
    /// Read session messages (loaded session, local disk cache, or archived collaboration records)
    Read {
        id: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Case-insensitive substring search in message text
        #[arg(long)]
        search: Option<String>,
        #[arg(
            long,
            value_name = "TIME",
            help = "Return only messages after this time (e.g. 7d, 24h, 2026-12-14, or RFC3339)"
        )]
        since: Option<String>,
    },
    /// Create an independent session (starts in the background by default)
    New {
        workspace: String,
        #[arg(long)]
        agent: ProviderName,
        #[arg(long, default_value = "New Session")]
        name: String,
        /// Initial model (exact value or unique label/substring match)
        #[arg(long)]
        model: Option<String>,
        /// Initial reasoning effort (e.g. low, medium, high)
        #[arg(long)]
        effort: Option<String>,
        /// Initial speed mode (e.g. default, priority)
        #[arg(long)]
        speed: Option<String>,
        /// Initial permission mode (terminal user only)
        #[arg(long)]
        permission: Option<String>,
        /// Initial option in KEY=VALUE format (repeatable)
        #[arg(long = "config", value_name = "KEY=VALUE", value_parser = parse_config_pair)]
        configs: Vec<ConfigPair>,
        /// Wait until the session is ready and return its config snapshot (enabled automatically when any config is passed)
        #[arg(long)]
        wait: bool,
        #[command(flatten)]
        message: Box<SessionMessage>,
        #[arg(long)]
        activate: bool,
        #[arg(
            long,
            conflicts_with_all = ["notify", "batch", "allow_delegation"],
            help = "Create as a regular tab session in the target workspace (not in collaboration panel, no report-back, no auto-archive)"
        )]
        standalone: bool,
        #[arg(
            long,
            help = "Automatically wake the calling session when the first task finishes"
        )]
        notify: bool,
        #[arg(
            long,
            conflicts_with = "activate",
            help = "Allow the new collaboration session to create child sessions when multi-level delegation is requested"
        )]
        allow_delegation: bool,
        #[arg(
            long,
            help = "Join the calling session's named batch (implies --notify; finish dispatching with batch-close)"
        )]
        batch: Option<String>,
    },
    /// Connect to a session in the background and load existing history
    Connect { id: String },
    /// Mark unread replies in a session as read
    MarkRead { id: String },
    /// Open a session tab in the window
    Open { id: String },
    /// Close a session tab
    Close { id: String },
    /// Archive one or more sessions, returning archived IDs and skip reasons
    Archive {
        #[arg(required = true, num_args = 1.., value_name = "ID")]
        ids: Vec<String>,
    },
    /// Restore a session from archive
    Restore { id: String },
    /// Delete a local session record
    Delete {
        id: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Send a message to a session (queued if busy)
    Send {
        id: String,
        #[command(flatten)]
        message: Box<SessionMessage>,
        #[arg(
            long,
            help = "Automatically wake the calling session when the message finishes"
        )]
        notify: bool,
        #[arg(
            long,
            help = "Join the calling session's named batch (implies --notify; finish dispatching with batch-close)"
        )]
        batch: Option<String>,
    },
    /// Close a named dispatch batch; summarizes once when all tasks finish
    BatchClose { batch: String },
    /// Wait for a reply by message ID; returns immediately on approval or question
    Wait {
        id: String,
        message: Uuid,
        /// Maximum seconds to wait (0 checks once)
        #[arg(long, default_value_t = 300)]
        timeout: u32,
    },
    /// Show the pending message queue for a session
    Queue { id: String },
    /// Remove a message from the queue
    Dequeue { id: String, message: Uuid },
    /// Move a queued message to the front
    MoveToFront { id: String, message: Uuid },
    /// Steer a queued message into the active turn
    Steer {
        id: String,
        message: Uuid,
        /// Steer only if the specified turn is still active (first item of active_messages from session watch)
        #[arg(long)]
        turn: Option<Uuid>,
    },
    /// Resume sending the pending queue
    Resume { id: String },
    /// Cancel an in-progress turn
    Cancel {
        id: String,
        /// Cancel only if this message is still in the active turn
        #[arg(long)]
        message: Option<Uuid>,
    },
    /// Set runtime model, reasoning effort, speed, or permission options
    Config {
        id: String,
        #[command(flatten)]
        options: ConfigOptions,
    },
    /// Confirm a pending approval option (terminal user only)
    Approve {
        id: String,
        request: Uuid,
        option: String,
        /// Confirm after reviewing the tool call and option
        #[arg(long)]
        confirm: bool,
    },
    /// Answer a pending question (terminal user only)
    Answer {
        id: String,
        request: Uuid,
        /// UTF-8 JSON object keyed by field ID; pass - to read from stdin
        #[arg(long, conflicts_with_all = ["decline", "cancel"])]
        #[serde(skip)]
        file: Option<PathBuf>,
        /// Decline the question
        #[arg(long, conflicts_with = "cancel")]
        decline: bool,
        /// Cancel this question
        #[arg(long)]
        cancel: bool,
        #[arg(skip)]
        values: Option<Value>,
    },
}

#[derive(clap::Args, Default, Serialize, Deserialize)]
pub struct ConfigOptions {
    #[arg(
        value_name = "KEY_OR_PAIR",
        help = "Pass KEY VALUE or one or more KEY=VALUE pairs"
    )]
    args: Vec<String>,
    #[arg(long, help = "Set model (exact value or unique label/substring match)")]
    model: Option<String>,
    #[arg(long, help = "Set reasoning effort")]
    effort: Option<String>,
    #[arg(long, help = "Set speed mode")]
    speed: Option<String>,
    #[arg(long, help = "Set permission mode (terminal user only)")]
    permission: Option<String>,
    #[arg(long = "config", value_name = "KEY=VALUE", value_parser = parse_config_pair, help = "Set any option (repeatable)")]
    configs: Vec<ConfigPair>,
}

impl ConfigOptions {
    pub fn single(key: String, value: String) -> Self {
        Self {
            configs: vec![ConfigPair { key, value }],
            ..Self::default()
        }
    }

    pub(super) fn from_preferences(
        model: Option<String>,
        effort: Option<String>,
        speed: Option<String>,
    ) -> Self {
        Self {
            model,
            effort,
            speed,
            ..Self::default()
        }
    }

    pub fn resolve(self) -> Result<Vec<ConfigPair>> {
        resolve_config_args(
            self.args,
            self.model,
            self.effort,
            self.speed,
            self.permission,
            self.configs,
        )
    }
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum GroupMember {
    #[command(about = "Show member session status, config, and pending approvals")]
    Show { group_id: Uuid, member_slug: String },
    #[command(about = "Open a member session in the window")]
    Open { group_id: Uuid, member_slug: String },
    #[command(about = "Rename an existing group member")]
    Rename {
        group_id: Uuid,
        member_slug: String,
        #[arg(long)]
        name: String,
    },
    #[command(about = "Connect and configure a member's model, effort, and other options")]
    Config {
        group_id: Uuid,
        member_slug: String,
        #[command(flatten)]
        options: ConfigOptions,
    },
    #[command(
        about = "Review a member approval in the window, or confirm with --confirm as terminal user"
    )]
    Approve {
        group_id: Uuid,
        member_slug: String,
        request: Uuid,
        option: String,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Group {
    #[command(about = "List group chats")]
    List {
        #[arg(long)]
        workspace: Option<String>,
    },
    #[command(about = "Show a group chat and its members")]
    Show { group_id: Uuid },
    #[command(about = "Open a group chat in the window")]
    Open { group_id: Uuid },
    #[command(about = "Close the current group chat, optionally verifying by group ID")]
    Close { group_id: Option<Uuid> },
    #[command(about = "Manage group member nicknames, sessions, config, and approvals")]
    Member {
        #[command(subcommand)]
        action: GroupMember,
    },
    #[command(about = "Designate an existing member as host, or use --clear to unset")]
    Host {
        group_id: Uuid,
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        member_slug: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    #[command(
        about = "Query unread @me mentions for group chats, or use --clear to mark a group as read"
    )]
    Mentions {
        group_id: Option<Uuid>,
        #[arg(long, requires = "group_id")]
        clear: bool,
    },
    #[command(about = "Read a group chat draft, save with --text, or clear with --clear")]
    Draft {
        group_id: Uuid,
        #[arg(long, conflicts_with = "clear")]
        text: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    #[command(about = "Create a group chat with its first member")]
    Create {
        workspace: String,
        #[arg(long)]
        name: String,
        #[arg(long, required_unless_present = "bot", conflicts_with = "bot")]
        agent: Option<ProviderName>,
        #[arg(long)]
        bot: Option<Uuid>,
        #[arg(long)]
        member: Option<String>,
        #[arg(long)]
        #[serde(default)]
        host: bool,
    },
    #[command(about = "Add a member to a group chat")]
    Add {
        group_id: Uuid,
        #[arg(long, required_unless_present = "bot", conflicts_with = "bot")]
        agent: Option<ProviderName>,
        #[arg(long)]
        bot: Option<Uuid>,
        #[arg(long)]
        member: Option<String>,
        #[arg(long)]
        host: bool,
    },
    #[command(about = "Remove a group member")]
    Remove { group_id: Uuid, member_slug: String },
    #[command(about = "Rename a group chat")]
    Rename {
        group_id: Uuid,
        #[arg(long)]
        name: String,
    },
    #[command(about = "Delete a group chat")]
    Delete {
        group_id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
    #[command(
        about = "Send a task to a group chat; supports leading @name, @all/@全体, @discuss/@讨论, and members can @me/@我 in the current round"
    )]
    Send {
        group_id: Uuid,
        #[arg(long)]
        text: String,
        #[arg(long, help = "Target member slug returned by group show")]
        to: Option<String>,
        #[arg(long, help = "Send to all members in parallel")]
        all: bool,
    },
    #[command(about = "Wait for a round and its relays/summary; returns on approval or question")]
    Wait {
        group_id: Uuid,
        round_id: Uuid,
        #[arg(
            long,
            default_value_t = 300,
            help = "Maximum seconds to wait (0 checks once)"
        )]
        timeout: u32,
    },
    #[command(about = "Read group messages")]
    Read {
        group_id: Uuid,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    #[command(about = "Show group chat running status")]
    Status { group_id: Uuid },
    #[command(about = "Stop all or a specific group member")]
    Stop {
        group_id: Uuid,
        #[arg(long)]
        member: Option<String>,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Bot {
    /// List global Bots
    List,
    /// Show Bot configuration
    Show { id: Uuid },
    /// Create a global Bot, or update when --id is passed (full access by default; terminal user only)
    Save {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        name: String,
        #[arg(long)]
        agent: ProviderName,
        /// Default model ID (empty string follows global setting)
        #[arg(long)]
        model: Option<String>,
        /// Default reasoning effort (auto follows global setting)
        #[arg(long, value_parser = ["auto", "none", "minimal", "low", "medium", "high", "xhigh"])]
        effort: Option<String>,
        /// Use fast mode
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        fast: Option<bool>,
        #[arg(long, help = "Comma-separated skill names, all, or none")]
        skills: Option<String>,
        #[arg(
            long,
            help = "MCP tool groups (workspace,session,bot,group,schedule,memory), all, or none"
        )]
        tools: Option<String>,
        #[arg(long, required_unless_present = "file", conflicts_with = "file")]
        text: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Delete a Bot configuration while keeping existing sessions
    Delete {
        id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
    /// Create a new session with a Bot in a workspace and send its task
    Run {
        workspace: String,
        id: Uuid,
        #[arg(long)]
        activate: bool,
        #[arg(
            long,
            help = "Automatically wake the calling session when the Bot task finishes"
        )]
        notify: bool,
        #[arg(
            long,
            help = "Join a collaboration batch; close with batch-close after dispatching"
        )]
        batch: Option<String>,
        #[arg(
            long,
            conflicts_with = "activate",
            help = "Allow the Bot to create child sessions when multi-level delegation is requested"
        )]
        allow_delegation: bool,
    },
}

#[derive(clap::Args, Serialize, Deserialize)]
pub struct ScheduleSaveArgs {
    #[arg(long)]
    pub id: Option<Uuid>,
    #[arg(long)]
    pub name: Option<String>,
    /// One-shot trigger time (YYYY-MM-DD HH:MM or RFC3339)
    #[arg(long, conflicts_with_all = ["every", "daily", "weekly", "cron"])]
    pub once: Option<String>,
    /// Fixed interval in minutes (1-10080)
    #[arg(long, conflicts_with_all = ["once", "daily", "weekly", "cron"])]
    pub every: Option<u32>,
    /// Daily trigger time (HH:MM, e.g. 09:00)
    #[arg(long, conflicts_with_all = ["once", "every", "weekly", "cron"])]
    pub daily: Option<String>,
    /// Weekly trigger (format: days@HH:MM, e.g. 1,3,5@09:30 or mon,fri@18:00)
    #[arg(long, conflicts_with_all = ["once", "every", "daily", "cron"])]
    pub weekly: Option<String>,
    /// Standard 5-field cron expression (min hour dom month dow, e.g. "0 9 * * 1-5")
    #[arg(long, conflicts_with_all = ["once", "every", "daily", "weekly"])]
    pub cron: Option<String>,
    /// Target workspace ID (for agent or Bot mode, defaults to scratch)
    #[arg(long)]
    pub workspace: Option<String>,
    /// Run with the specified agent
    #[arg(long, conflicts_with_all = ["bot", "session", "group"])]
    pub agent: Option<ProviderName>,
    /// Specify model (agent mode only)
    #[arg(long)]
    pub model: Option<String>,
    /// Run with the specified global Bot
    #[arg(long, conflicts_with_all = ["agent", "session", "group"])]
    pub bot: Option<Uuid>,
    /// Send message to an existing session
    #[arg(long, conflicts_with_all = ["agent", "bot", "group"])]
    pub session: Option<String>,
    /// Send message to a group chat
    #[arg(long, conflicts_with_all = ["agent", "bot", "session"])]
    pub group: Option<Uuid>,
    /// Reuse a dedicated session in agent/Bot mode
    #[arg(long)]
    pub reuse_session: Option<bool>,
    /// Task prompt (in Bot mode, omit to use the Bot's default prompt)
    #[arg(long, conflicts_with = "file")]
    pub text: Option<String>,
    /// Read task prompt from a UTF-8 file
    #[arg(long, conflicts_with = "text")]
    pub file: Option<PathBuf>,
    /// Whether the schedule is enabled (enabled by default when creating)
    #[arg(long)]
    pub enabled: Option<bool>,
    /// Run once on next workbench launch if a scheduled run was missed
    #[arg(long)]
    pub catch_up: Option<bool>,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Schedule {
    /// List all scheduled tasks
    List {
        /// List only enabled tasks
        #[arg(long)]
        enabled: bool,
    },
    /// Show details and recent run history for a scheduled task
    Show {
        id: Uuid,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Create or update a scheduled task (pass --id to update an existing one)
    Save(Box<ScheduleSaveArgs>),
    /// Enable a scheduled task
    Enable { id: Uuid },
    /// Pause a scheduled task
    Disable { id: Uuid },
    /// Manually run a scheduled task immediately
    Run { id: Uuid },
    /// Delete a scheduled task
    Delete {
        id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Memory {
    /// List global, project, and Bot memory targets
    Targets,
    /// List memory entries (target: global, project, project:KEY, self, or Bot UUID)
    List {
        #[arg(long, default_value = "global")]
        target: String,
    },
    /// Add a memory entry (target: global, project, project:KEY, self, or Bot UUID)
    Add {
        #[arg(long)]
        target: String,
        #[arg(long)]
        text: String,
    },
    /// Update the memory entry at a 1-based index
    Update {
        #[arg(long)]
        target: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        text: String,
    },
    /// Delete the memory entry at a 1-based index
    Delete {
        #[arg(long)]
        target: String,
        #[arg(long)]
        index: usize,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Terminal {
    /// List open terminal tabs
    List {
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Launch or reuse a workspace terminal
    Open { workspace: String },
    /// Read the current terminal screen
    Read {
        workspace: String,
        #[arg(long)]
        terminal: Option<Uuid>,
    },
    /// Send text input (use --enter to execute a command line)
    Send {
        workspace: String,
        #[arg(long)]
        terminal: Option<Uuid>,
        #[arg(long)]
        text: String,
        #[arg(long)]
        enter: bool,
    },
    /// Close workspace terminals (pass --terminal to close only that tab)
    Close {
        workspace: String,
        #[arg(long)]
        terminal: Option<Uuid>,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Script {
    /// List project scripts (defaults to the current workspace's project)
    List {
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Show details for a script (by UUID or name)
    Show {
        script: String,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Add a project script
    Add {
        #[arg(long)]
        name: String,
        #[arg(long)]
        command: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Update a project script (by UUID or name)
    Update {
        script: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        command: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Delete a project script (by UUID or name)
    Delete {
        script: String,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Run a project script in a workspace terminal
    Run {
        script: String,
        #[arg(long)]
        workspace: Option<String>,
        /// Open and switch to the terminal panel if the workspace is active
        #[arg(long)]
        activate: bool,
    },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum GitArea {
    Staged,
    Working,
    Untracked,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Git {
    /// Show branch and file changes
    Status { workspace: String },
    /// Show diff for a single file
    Diff {
        workspace: String,
        path: String,
        #[arg(long)]
        area: GitArea,
    },
    /// Stage a workspace file
    Stage { workspace: String, path: String },
    /// Unstage a file
    Unstage { workspace: String, path: String },
    /// Review the staging area and return a confirmation token for committing
    Review { workspace: String },
    /// Commit the reviewed staged changes
    Commit {
        workspace: String,
        #[arg(long)]
        message: String,
        #[arg(long)]
        reviewed: String,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum File {
    /// List files in a workspace directory
    List {
        workspace: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Read a preview of a workspace file
    Read { workspace: String, path: PathBuf },
    /// Preview a file in the current workspace's right panel
    Preview {
        workspace: String,
        path: PathBuf,
        #[arg(long)]
        line: Option<u32>,
    },
    /// Copy the file path to the clipboard
    CopyPath { workspace: String, path: PathBuf },
    /// Copy the file contents to the clipboard
    CopyContent { workspace: String, path: PathBuf },
    /// Open the file with the system default application
    Open { workspace: String, path: PathBuf },
    /// Reveal the file in the system file manager
    Reveal { workspace: String, path: PathBuf },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Settings {
    /// View appearance, general, and sidebar settings
    Get,
    /// Save a setting as a JSON value
    Set { key: String, value: String },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Provider {
    /// Show provider statuses
    List,
    /// Show available models and config options for providers
    Models {
        #[arg(long)]
        agent: Option<ProviderName>,
        /// Force re-probing supported provider model catalogs
        #[arg(long)]
        refresh: bool,
    },
    /// Start re-detecting provider statuses
    Refresh,
    /// Enable a provider
    Enable { agent: ProviderName },
    /// Disable a provider
    Disable { agent: ProviderName },
    /// Start install, update, uninstall, login, or logout in the UI
    Manage {
        agent: ProviderName,
        operation: ProviderOperation,
    },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum ProviderOperation {
    Install,
    Update,
    Uninstall,
    Login,
    Logout,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Panel {
    /// Expand or switch to a panel
    Open { panel: PanelName },
    /// Close a panel tab
    Close { panel: PanelName },
    /// Set left or right sidebar visibility
    Sidebar {
        side: SidebarName,
        visibility: Visibility,
    },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum SidebarName {
    Left,
    Right,
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum Visibility {
    Show,
    Hide,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Editor {
    /// List detected editors
    List,
    /// Open a workspace in a detected editor
    Open { workspace: String, name: String },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum PanelName {
    Files,
    Review,
    Terminal,
    SideChat,
    Browser,
}

pub const DATA_DIR: &str = "YI_CODE_DATA_DIR";
pub const SESSION_ID: &str = "YI_CODE_SESSION_ID";
pub const WORKSPACE_ID: &str = "YI_CODE_WORKSPACE_ID";
pub const CLI_PATH: &str = "YI_CODE_CLI";
const SKILLS: &str = "YI_CODE_SKILLS";
const TOOLS: &str = "YI_CODE_TOOLS";
const INSTRUCTIONS_EN: &str = "This session is managed by yi-code. Use enabled workbench tools as authorized by the user and leave approvals to the user. See `& $env:YI_CODE_CLI --help` for CLI help.";
const INSTRUCTIONS_ZH: &str = "本会话由 yi-code 托管。按用户授权使用已启用的工作台工具，审批交给用户。CLI 帮助见 `& $env:YI_CODE_CLI --help`。";

#[derive(Serialize, Deserialize)]
pub struct HostContext {
    executable: PathBuf,
    data_dir: PathBuf,
    workspace: String,
    session: String,
    persona_section: Option<String>,
    skills: Option<Vec<String>>,
    tools: Option<Vec<String>>,
}

impl HostContext {
    pub fn new(data_dir: &Path, workspace: &str, session: &str) -> Option<Self> {
        let executable = background::cli_executable().ok()?;
        executable.is_file().then(|| Self {
            executable,
            data_dir: data_dir.to_owned(),
            workspace: workspace.to_owned(),
            session: session.to_owned(),
            persona_section: None,
            skills: None,
            tools: None,
        })
    }

    pub fn with_persona_section(mut self, section: impl Into<String>) -> Self {
        let section = section.into();
        if !section.trim().is_empty() {
            self.persona_section = Some(section);
        }
        self
    }

    pub fn set_capabilities(&mut self, skills: Option<Vec<String>>, tools: Option<Vec<String>>) {
        self.skills = skills;
        self.tools = tools;
    }

    fn environment(&self) -> std::collections::BTreeMap<String, String> {
        let mut env = std::collections::BTreeMap::from([
            (
                CLI_PATH.to_owned(),
                self.executable.to_string_lossy().into_owned(),
            ),
            (
                DATA_DIR.to_owned(),
                self.data_dir.to_string_lossy().into_owned(),
            ),
            (WORKSPACE_ID.to_owned(), self.workspace.clone()),
            (SESSION_ID.to_owned(), self.session.clone()),
        ]);
        for (key, selected) in [(SKILLS, &self.skills), (TOOLS, &self.tools)] {
            if let Some(names) = selected {
                env.insert(key.to_owned(), json!(names).to_string());
            }
        }
        env
    }

    pub fn mcp_command(
        &self,
    ) -> Result<(
        String,
        Vec<String>,
        std::collections::BTreeMap<String, String>,
    )> {
        // 会话 Worker 已从引擎副本启动，复用它可避免托管 MCP 占用安装目录。
        let worker = std::env::current_exe()?
            .into_os_string()
            .into_string()
            .map_err(|_| {
                anyhow::anyhow!(t(
                    "Background process path cannot be passed to the agent",
                    "后台进程路径无法传给智能体"
                ))
            })?;
        Ok((
            worker,
            vec![background::MCP_FLAG.into()],
            self.environment(),
        ))
    }

    pub fn configure(&self, command: &mut std::process::Command) {
        command
            .env_remove(SKILLS)
            .env_remove(TOOLS)
            .envs(self.environment());
    }

    pub fn instructions(&self, memory: Option<&str>) -> String {
        let mut parts = Vec::new();
        if let Some(persona) = &self.persona_section
            && !persona.trim().is_empty()
        {
            parts.push(persona.trim().to_owned());
        }
        parts.push(crate::tf!(
            "Current session: workspace_id={}, session_id={}\n{}",
            "当前会话：workspace_id={}，session_id={}\n{}",
            self.workspace,
            self.session,
            t(INSTRUCTIONS_EN, INSTRUCTIONS_ZH),
        ));
        if self.skills.as_ref().is_none_or(|skills| !skills.is_empty()) {
            parts.push(
                t(
                    "When operating the workbench or reviewing code, use yi_skill_list to discover applicable skills and yi_skill_read to load them as needed. When the user requests assistance from another agent, model, or Bot, or asks for asynchronous/multi-threaded work, read yi-orchestration and use workbench collaboration. For a second opinion, two-party consultation, or task handoff, read yi-advisor, yi-committee, or yi-handoff respectively. Use native subagents for internal work within the current session.",
                    "操作工作台或代码审查时，用 yi_skill_list 发现适用技能，按需用 yi_skill_read 读取。用户指定智能体、模型、Bot 协助或要求异步、多线程时，读取 yi-orchestration，使用工作台协作。要第二意见、两方会诊或交接任务时，分别读取 yi-advisor、yi-committee、yi-handoff。原生子代理用于当前会话内部工作。",
                )
                .into(),
            );
        }
        if let Some(section) = memory
            && !section.trim().is_empty()
        {
            parts.push(section.trim().to_owned());
        }
        parts.join("\n\n")
    }

    pub fn prompt_prefix(&self, memory: &str) -> String {
        format!(
            "[yi-code CLI]\n{}\n[/yi-code CLI]\n\n",
            self.instructions(Some(memory))
        )
    }
}

pub fn user_text(text: &str) -> &str {
    text.strip_prefix("[yi-code CLI]\n")
        .or_else(|| text.strip_prefix("[yi-code CLI]\r\n"))
        .and_then(|body| {
            body.split_once("\n[/yi-code CLI]\n\n")
                .or_else(|| body.split_once("\r\n[/yi-code CLI]\r\n\r\n"))
                .or_else(|| body.split_once("\n[/yi-code CLI]\n"))
                .or_else(|| body.split_once("\r\n[/yi-code CLI]\r\n"))
        })
        .map_or(text, |(_, rest)| rest)
}

#[cfg(windows)]
fn local_app_data_known_folder() -> PathBuf {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
    };
    let mut raw = std::ptr::null_mut();
    let hr =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, std::ptr::null_mut(), &mut raw) };
    assert!(
        hr >= 0 && !raw.is_null(),
        "{}",
        crate::tf!(
            "Failed to locate Windows LocalAppData directory: {hr:#x}",
            "无法定位 Windows LocalAppData 目录: {hr:#x}"
        )
    );
    let len = unsafe {
        let mut n = 0;
        while *raw.add(n) != 0 {
            n += 1;
        }
        n
    };
    let path = PathBuf::from(OsString::from_wide(unsafe {
        std::slice::from_raw_parts(raw, len)
    }));
    unsafe { CoTaskMemFree(raw.cast()) };
    path
}

#[cfg(target_os = "macos")]
fn local_app_data_known_folder() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_else(|| panic!("{}", t("Missing user home directory", "缺少用户主目录")))
        .join("Library/Application Support")
}

fn has_legacy_data(dir: &Path) -> bool {
    dir.join("library").join("workspace.json").is_file()
        || dir.join("workspace.json").is_file()
        || dir.join("settings.json").is_file()
}

fn resolve_default_data_dir(
    override_dir: Option<std::ffi::OsString>,
    legacy_dir: Option<PathBuf>,
    local_app_data: Option<std::ffi::OsString>,
    known_folder: impl FnOnce() -> PathBuf,
) -> PathBuf {
    if let Some(dir) = override_dir.filter(|v| !v.is_empty()).map(PathBuf::from) {
        return dir;
    }
    if let Some(dir) = legacy_dir.filter(|dir| has_legacy_data(dir)) {
        return dir;
    }
    local_app_data
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(known_folder)
        .join("yi-code")
        .join("data")
}

pub fn default_data_dir() -> PathBuf {
    resolve_default_data_dir(
        std::env::var_os(DATA_DIR),
        std::env::current_exe()
            .ok()
            .map(|exe| exe.with_file_name("data")),
        std::env::var_os("LOCALAPPDATA"),
        local_app_data_known_folder,
    )
}

pub fn identity() -> Value {
    json!({"session_id": std::env::var(SESSION_ID).ok(), "workspace_id": std::env::var(WORKSPACE_ID).ok()})
}

fn selection(key: &str) -> Result<Option<Vec<String>>> {
    std::env::var_os(key)
        .map(|raw| {
            serde_json::from_str(&raw.to_string_lossy())
                .with_context(|| crate::tf!("Invalid {key} list", "无效的 {key} 列表"))
        })
        .transpose()
}

fn skill_command(dir: &Path, action: Skill) -> Result<Value> {
    use crate::skills;
    if matches!(
        action,
        Skill::Install { .. } | Skill::Export { .. } | Skill::Remove { .. }
    ) {
        ensure!(
            std::env::var_os(SESSION_ID).is_none(),
            t(
                "Installing, exporting, and removing skills must be run by the user in a regular terminal",
                "安装、导出和移除技能由用户在普通终端中执行"
            )
        );
    }
    let selected = selection(SKILLS)?;
    let enabled = |name: &str| {
        selected
            .as_ref()
            .is_none_or(|names| names.iter().any(|n| n == name))
    };
    match action {
        Skill::List => Ok(json!(
            skills::list(dir)?
                .into_iter()
                .filter(|s| enabled(&s.name))
                .collect::<Vec<_>>()
        )),
        Skill::Read { name } => {
            ensure!(
                enabled(&name),
                t(
                    "This skill is not enabled for the current Bot",
                    "当前 Bot 未启用此技能"
                )
            );
            Ok(json!({"name": name, "content": skills::read(dir, &name)?}))
        }
        Skill::Install { source } => Ok(json!(skills::install(dir, &source)?)),
        Skill::Export { name, destination } => {
            skills::export(dir, &name, &destination)?;
            Ok(json!({"name": name, "destination": destination}))
        }
        Skill::Remove { name } => {
            skills::remove(dir, &name)?;
            Ok(json!({"removed": name}))
        }
    }
}

pub struct Invocation {
    pub command: Command,
    pub sender: Option<String>,
    pub reply: oneshot::Sender<Result<Value>>,
    pub watch: Option<async_channel::Sender<Arc<Value>>>,
}

#[derive(Serialize, Deserialize)]
struct Request {
    command: Command,
    sender: Option<String>,
}

impl Request {
    fn new(command: Command) -> Self {
        Self {
            command,
            sender: std::env::var(SESSION_ID).ok(),
        }
    }

    fn is_watch(&self) -> bool {
        matches!(
            self.command,
            Command::Session {
                action: Session::Watch { .. } | Session::WatchList { .. }
            }
        )
    }

    async fn invoke(
        self,
        inbox: async_channel::Sender<Invocation>,
        watch: Option<async_channel::Sender<Arc<Value>>>,
    ) -> Result<Result<Value>> {
        let (reply, result) = oneshot::channel();
        inbox
            .send(Invocation {
                command: self.command,
                sender: self.sender,
                reply,
                watch,
            })
            .await
            .context(t("Application has closed", "应用已关闭"))?;
        // A handoff can drop the host before it replies. Close the pipe so a
        // waiting client can reconnect. Only command errors go on the wire.
        result
            .await
            .context(t("Command did not return a result", "命令没有返回结果"))
    }
}

pub use yi_session::{CommandError, ErrorCode};
type Reply = std::result::Result<Value, CommandError>;

pub fn error_response(error: &anyhow::Error) -> Value {
    let failure = CommandError::from_error(error);
    json!({"ok":false, "code":failure.code, "error":failure.error})
}

const MAX_PACKET: usize = 16 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(65);

fn pipe_name(dir: &Path) -> Result<String> {
    let dir = dir.canonicalize().context(t(
        "Application data directory not found; run `yi serve` or start the workbench first",
        "找不到应用数据目录，请先运行 yi serve 或启动工作台",
    ))?;
    let digest = Sha256::digest(dir.to_string_lossy().to_lowercase().as_bytes());
    Ok(ipc::endpoint(&format!("{digest:x}")))
}

fn read_task_file(path: &Path) -> Result<String> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let metadata = path.metadata().with_context(|| {
        crate::tf!(
            "Failed to access task file: {}",
            "无法访问任务文件：{}",
            path.display()
        )
    })?;
    ensure!(
        metadata.is_file(),
        crate::tf!(
            "Task file must be a regular file: {}",
            "任务文件必须是普通文件：{}",
            path.display()
        )
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .with_context(|| {
            crate::tf!(
                "Failed to read task file: {}",
                "无法读取任务文件：{}",
                path.display()
            )
        })?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        t("Task file exceeds 1 MiB", "任务文件超过 1 MiB")
    );
    let mut text = String::from_utf8(bytes).with_context(|| {
        crate::tf!(
            "Failed to read UTF-8 task file: {}",
            "无法读取 UTF-8 任务文件：{}",
            path.display()
        )
    })?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    Ok(text)
}

pub fn call(dir: Option<&Path>, command: Command) -> Result<Value> {
    let default = default_data_dir();
    let dir = dir.unwrap_or(&default);
    if let Command::Skill { action } = command {
        return skill_command(dir, action);
    }
    call_ipc(dir, command, true)
}

/// 在调用线程向已运行的宿主发送命令。宿主缺席时返回连接错误。
pub fn call_connected(dir: &Path, command: Command) -> Result<Value> {
    call_ipc(dir, command, false)
}

fn call_ipc(dir: &Path, command: Command, allow_start: bool) -> Result<Value> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(dispatch(dir, command, allow_start))
}

/// 在调用线程持续接收完整会话快照，回调返回错误时断开订阅。
pub fn watch(dir: &Path, action: Session, on_event: impl FnMut(Value) -> Result<()>) -> Result<()> {
    watch_until(dir, action, on_event, std::future::pending())
}

/// 在调用线程订阅已运行宿主。收到停止信号或所有发送端释放时断开并成功返回。
pub fn watch_connected(
    dir: &Path,
    id: String,
    stop: async_channel::Receiver<()>,
    on_event: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    watch_until(
        dir,
        Session::Watch { id, history: false },
        on_event,
        async {
            let _ = stop.recv().await;
        },
    )
}

fn watch_until(
    dir: &Path,
    action: Session,
    mut on_event: impl FnMut(Value) -> Result<()>,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let subscription = async {
        let pipe = pipe_name(dir)?;
        let request = Request::new(Command::Session { action });
        let (mut stream, mut reply) = timeout(DEADLINE, async {
            let mut stream = open_request(&pipe, &request, None).await?;
            let reply: Reply = read_packet(&mut stream).await?;
            Result::<_>::Ok((stream, reply))
        })
        .await
        .context(ErrorCode::Timeout.message(t(
            "Timed out waiting for initial session snapshot",
            "等待会话首份快照超时",
        )))??;
        loop {
            on_event(reply.map_err(anyhow::Error::new)?)?;
            // 消费完才确认，慢客户端等待期间只保留最新的待发快照。
            stream.write_u8(1).await?;
            reply = read_packet(&mut stream).await.context(
                ErrorCode::Disconnected
                    .message(t("Session subscription disconnected", "会话订阅已断开")),
            )?;
        }
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::select! {
                biased;
                _ = stop => Ok(()),
                result = subscription => result,
            }
        })
}

async fn dispatch(dir: &Path, mut command: Command, allow_start: bool) -> Result<Value> {
    let pipe = pipe_name(dir)?;
    let mut staged = Vec::new();
    match &mut command {
        Command::Session {
            action: Session::New { message, .. } | Session::Send { message, .. },
        } => {
            if let Some(path) = message.file.take() {
                message.text = Some(read_task_file(&path)?);
            }
            if !message.attach.is_empty() {
                (message.attachments, staged) =
                    crate::attachment::stage_paths(&message.attach, &dir.join("attachments"))?;
            }
        }
        Command::Session {
            action: Session::Answer { file, values, .. },
        } => {
            if let Some(path) = file.take() {
                let text = if path == Path::new("-") {
                    const LIMIT: u64 = 1024 * 1024;
                    let mut text = String::new();
                    std::io::stdin().take(LIMIT + 1).read_to_string(&mut text)?;
                    ensure!(
                        text.len() as u64 <= LIMIT,
                        t("Answer exceeds 1 MiB", "回答超过 1 MiB")
                    );
                    text
                } else {
                    read_task_file(&path)?
                };
                *values = Some(
                    serde_json::from_str(text.trim_start_matches('\u{feff}'))
                        .context(t("Answer must be a JSON object", "回答必须是 JSON 对象"))?,
                );
            }
        }
        Command::Bot {
            action: Bot::Save { text, file, .. },
        } => {
            if let Some(path) = file.take() {
                *text = Some(read_task_file(&path)?);
            }
        }
        Command::Schedule {
            action: Schedule::Save(args),
        } => {
            if let Some(path) = args.file.take() {
                args.text = Some(read_task_file(&path)?);
            }
        }
        Command::Project {
            action: Project::Add { path, .. },
        } => *path = std::path::absolute(&*path)?,
        Command::Workspace {
            action: Workspace::Create {
                project, worktree, ..
            },
        } => {
            *project = std::path::absolute(&*project)?;
            if let Some(path) = worktree {
                *path = std::path::absolute(&*path)?;
            }
        }
        Command::Workspace {
            action:
                Workspace::Edit {
                    worktree: Some(path),
                    ..
                },
        } => *path = std::path::absolute(&*path)?,
        _ => {}
    }
    let wait = match &command {
        Command::Session {
            action: Session::Wait { timeout, .. },
        }
        | Command::Group {
            action: Group::Wait { timeout, .. },
        } => Duration::from_secs(u64::from(*timeout)),
        _ => Duration::ZERO,
    };
    let request = Request::new(command);
    let launch_dir =
        (allow_start && !request.is_watch() && request.command.background_capable()).then_some(dir);
    if wait.is_zero() {
        call_pipe(&pipe, &request, launch_dir, staged).await
    } else {
        wait_for_reply(&pipe, &request, launch_dir, wait).await
    }
}

async fn wait_for_reply(
    pipe: &str,
    request: &Request,
    launch_dir: Option<&Path>,
    wait: Duration,
) -> Result<Value> {
    let mut latest = None;
    let followed = timeout(wait, async {
        loop {
            let status = match call_pipe(pipe, request, launch_dir, Vec::new()).await {
                Err(error)
                    if error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            std::io::ErrorKind::BrokenPipe
                                | std::io::ErrorKind::UnexpectedEof
                                | std::io::ErrorKind::ConnectionReset
                        )
                    }) =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                result => result?,
            };
            if !matches!(status["state"].as_str(), Some("queued" | "running")) {
                return Ok(status);
            }
            latest = Some(status);
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await;
    match followed {
        Ok(result) => result,
        Err(_) => {
            let mut status = latest.context(t(
                "Timed out before receiving message status",
                "等待超时，尚未取得消息状态",
            ))?;
            status["timed_out"] = json!(true);
            Ok(status)
        }
    }
}

async fn call_pipe(
    pipe: &str,
    request: &Request,
    launch_dir: Option<&Path>,
    staged: Vec<tempfile::TempDir>,
) -> Result<Value> {
    let mut submitted = false;
    let result = timeout(DEADLINE, async {
        let mut stream = open_request(pipe, request, launch_dir).await?;
        submitted = true;
        let reply: Reply = read_packet(&mut stream).await?;
        submitted = reply.is_ok();
        stream.write_u8(1).await?;
        reply.map_err(anyhow::Error::new)
    })
    .await;
    // 请求写完后丢失回执时，宿主可能已持久化消息，必须保留附件。
    if submitted {
        for directory in staged {
            let _ = directory.keep();
        }
    }
    result.context(ErrorCode::Timeout.message(t(
        "Timed out waiting for command result; check status before retrying",
        "命令结果等待超时，请先查询状态再决定是否重试",
    )))?
}

async fn open_request(
    pipe: &str,
    request: &Request,
    launch_dir: Option<&Path>,
) -> Result<ipc::ClientStream> {
    let mut launching = false;
    let start = Instant::now();
    let mut stream = loop {
        match (ipc::connect(pipe).await, launch_dir) {
            (Ok(stream), _) => break stream,
            (Err(error), _) if error.raw_os_error() == Some(231) => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            (Err(error), Some(dir))
                if error.kind() == std::io::ErrorKind::NotFound
                    && start.elapsed() < Duration::from_secs(12) =>
            {
                if !launching {
                    launching = background::start(dir)?;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            (Err(error), _) => {
                return Err(error).context(ErrorCode::Disconnected.message(t(
                    "Failed to connect to yi-code; verify that `yi serve` or the workbench is running for this data directory",
                    "无法连接 yi-code，请确认该数据目录的 yi serve 或工作台正在运行",
                )));
            }
        }
    };
    write_packet(&mut stream, request).await?;
    Ok(stream)
}

pub fn serve(dir: &Path, inbox: async_channel::Sender<Invocation>) -> Result<()> {
    let pipe = pipe_name(dir)?;
    let (ready, startup) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("yi-cli".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => runtime.block_on(listen(&pipe, inbox, ready)),
                Err(error) => {
                    let _ = ready.send(Err(error.into()));
                }
            }
        })?;
    startup
        .recv()
        .context(t("CLI failed to start", "CLI 未能启动"))?
}

async fn listen(
    pipe: &str,
    inbox: async_channel::Sender<Invocation>,
    ready: std::sync::mpsc::SyncSender<Result<()>>,
) {
    let mut server = match ipc::Listener::bind(pipe) {
        Ok(server) => server,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    let slots = Arc::new(Semaphore::new(16));
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return;
        };
        let Ok(stream) = server.accept().await else {
            return;
        };
        let inbox = inbox.clone();
        tokio::spawn(async move {
            let _ = handle(stream, inbox, slot).await;
        });
    }
}

#[cfg(windows)]
pub fn make_pipe(pipe: &str, first: bool) -> Result<ServerStream> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SECURITY_ATTRIBUTES,
        },
    };
    let sddl: Vec<u16> = "D:P(A;;GA;;;OW)(A;;GA;;;SY)\0".encode_utf16().collect();
    let mut descriptor = std::ptr::null_mut();
    // Owner Rights limits access to the Windows account that owns the pipe.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context(t(
            "Failed to create CLI pipe security descriptor",
            "无法创建 CLI 管道访问规则",
        ));
    }
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let result = unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                pipe,
                (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
            )
    };
    unsafe {
        LocalFree(descriptor);
    }
    result.context(t(
        "Failed to create yi-code CLI pipe",
        "无法创建 yi-code CLI 管道",
    ))
}

async fn handle(
    mut stream: ServerStream,
    inbox: async_channel::Sender<Invocation>,
    slot: OwnedSemaphorePermit,
) -> Result<()> {
    let deadline = Instant::now() + DEADLINE + Duration::from_secs(2);
    let request: Request = timeout_at(deadline, read_packet(&mut stream)).await??;
    if !request.is_watch() {
        return timeout_at(deadline, async {
            let result = request.invoke(inbox, None).await?;
            send_reply(&mut stream, result).await
        })
        .await?;
    }

    drop(slot);
    let (watch, updates) = async_channel::bounded(1);
    // 客户端只在收到完整帧后确认。等待快照期间读到 EOF 即可释放订阅。
    let initial = tokio::select! {
        _ = stream.read_u8() => return Ok(()),
        result = request.invoke(inbox, Some(watch)) => result?,
    };
    send_reply(&mut stream, initial).await?;
    loop {
        tokio::select! {
            _ = stream.read_u8() => return Ok(()),
            update = updates.recv() => {
                let Ok(snapshot) = update else { return Ok(()) };
                send_reply(&mut stream, Ok(snapshot.as_ref())).await?;
            }
        }
    }
}

async fn send_reply(stream: &mut ServerStream, result: Result<impl Serialize>) -> Result<()> {
    let packet = result.as_ref().map_err(CommandError::from_error);
    write_packet(stream, &packet).await?;
    stream.read_u8().await?;
    result.map(drop)
}

async fn write_packet(
    stream: &mut (impl AsyncWriteExt + Unpin),
    value: &impl Serialize,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= MAX_PACKET,
        t(
            "Data exceeds CLI packet size limit",
            "数据超过 CLI 大小上限"
        )
    );
    stream.write_u32_le(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}

async fn read_packet<T: DeserializeOwned>(stream: &mut (impl AsyncReadExt + Unpin)) -> Result<T> {
    let len = stream.read_u32_le().await? as usize;
    ensure!(
        len <= MAX_PACKET,
        t(
            "Data exceeds CLI packet size limit",
            "数据超过 CLI 大小上限"
        )
    );
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_connected_requires_a_running_host() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("workspace.lock"), "")?;
        for command in [
            Command::Status,
            Command::Session {
                action: Session::Wait {
                    id: "session".into(),
                    message: Uuid::new_v4(),
                    timeout: 5,
                },
            },
        ] {
            let error = call_connected(dir.path(), command).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .map(std::io::Error::kind),
                Some(std::io::ErrorKind::NotFound)
            );
        }
        assert!(!dir.path().join("window.lock").exists());
        assert!(!dir.path().join("controller.lock").exists());
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn call_connected_dispatches_to_the_running_host() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut listener = ipc::Listener::bind(&pipe_name(dir.path())?)?;
        let (inbox, requests) = async_channel::bounded(1);
        let slot = Arc::new(Semaphore::new(1)).acquire_owned().await?;
        let server =
            tokio::spawn(async move { handle(listener.accept().await?, inbox, slot).await });
        let data_dir = dir.path().to_owned();
        let client = tokio::task::spawn_blocking(move || {
            call_connected(
                &data_dir,
                Command::Project {
                    action: Project::Add {
                        path: "project".into(),
                        name: None,
                    },
                },
            )
        });

        timeout(Duration::from_secs(5), async {
            let Invocation { command, reply, .. } = requests.recv().await?;
            let Command::Project {
                action: Project::Add { path, .. },
            } = command
            else {
                panic!("宿主未收到项目添加命令");
            };
            assert_eq!(path, std::path::absolute("project")?);
            let value = json!({"added": true});
            reply.send(Ok(value.clone())).unwrap();
            assert_eq!(client.await??, value);
            server.await?
        })
        .await?
    }

    #[tokio::test(flavor = "current_thread")]
    async fn watch_connected_releases_the_subscription_without_updates() -> Result<()> {
        for (send_stop, send_snapshot) in [(true, true), (false, true), (true, false)] {
            let dir = tempfile::tempdir()?;
            let mut listener = ipc::Listener::bind(&pipe_name(dir.path())?)?;
            let (inbox, requests) = async_channel::bounded(1);
            let slot = Arc::new(Semaphore::new(1)).acquire_owned().await?;
            let server =
                tokio::spawn(async move { handle(listener.accept().await?, inbox, slot).await });
            let (stop, stopped) = async_channel::bounded(1);
            let (events, snapshots) = async_channel::bounded(1);
            let (done, finished) = oneshot::channel();
            let data_dir = dir.path().to_owned();
            let client = std::thread::spawn(move || {
                let result = watch_connected(&data_dir, "session".into(), stopped, |snapshot| {
                    events.try_send(snapshot)?;
                    Ok(())
                });
                let _ = done.send(result);
            });

            timeout(Duration::from_secs(5), async {
                let Invocation { reply, watch, .. } = requests.recv().await?;
                let watch = watch.unwrap();
                if send_snapshot {
                    let snapshot = json!({"id": "session"});
                    reply.send(Ok(snapshot.clone())).unwrap();
                    assert_eq!(snapshots.recv().await?, snapshot);
                }
                if send_stop {
                    stop.send(()).await?;
                } else {
                    drop(stop);
                }
                finished.await??;
                watch.closed().await;
                // 若取消恰好赶在确认之前，服务端可在等待确认时看到断开。
                let _ = server.await?;
                Ok::<_, anyhow::Error>(())
            })
            .await??;
            client.join().unwrap();
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handoff_closes_the_pipe_while_command_errors_reach_the_client() -> Result<()> {
        for handoff in [true, false] {
            let path = ipc::endpoint(&format!("test-{}", Uuid::new_v4()));
            let mut listener = ipc::Listener::bind(&path)?;
            let (inbox, requests) = async_channel::bounded(1);
            let slot = Arc::new(Semaphore::new(1)).acquire_owned().await?;
            let server =
                tokio::spawn(async move { handle(listener.accept().await?, inbox, slot).await });
            let mut stream = ipc::connect(&path).await?;
            write_packet(&mut stream, &Request::new(Command::Status)).await?;
            let request = requests.recv().await?;
            if handoff {
                drop(request);
                assert_eq!(stream.read(&mut [0]).await?, 0);
            } else {
                let _ = request
                    .reply
                    .send(Err(ErrorCode::SessionNotFound.message("会话已归档").into()));
                let reply: Reply = read_packet(&mut stream).await?;
                let error = reply.unwrap_err();
                assert_eq!(error.code, ErrorCode::SessionNotFound);
                assert_eq!(error.error, "会话已归档");
                stream.write_u8(1).await?;
            }
            assert!(server.await?.is_err());
        }
        Ok(())
    }

    #[test]
    fn reads_utf8_task_file_with_optional_signature() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("中文 提示.md");
        let body = "  中文\r\n第二行 🧪\n末尾\u{feff}  \n";
        for prefix in ["", "\u{feff}"] {
            std::fs::write(&path, format!("{prefix}{body}")).unwrap();
            assert_eq!(read_task_file(&path).unwrap(), body);
        }
        std::fs::write(&path, "\u{feff}").unwrap();
        assert_eq!(read_task_file(&path).unwrap(), "");
    }

    #[test]
    fn task_file_size_limit_includes_signature_and_uses_bytes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("任务.md");
        const MAX_BYTES: usize = 1024 * 1024;
        let mut bytes = format!("\u{feff}{}a", "中".repeat((MAX_BYTES - 4) / 3)).into_bytes();
        assert_eq!(bytes.len(), MAX_BYTES);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read_task_file(&path).unwrap().len(), MAX_BYTES - 3);
        bytes.push(b'a');
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            read_task_file(&path).unwrap_err().to_string(),
            "Task file exceeds 1 MiB"
        );
    }

    #[test]
    fn parses_session_new_with_inline_configs() {
        let parsed = Arguments::try_parse_from([
            "yi",
            "--json",
            "session",
            "new",
            "ws-1",
            "--agent",
            "codex",
            "--model",
            "auto/gpt-6.2-sol",
            "--effort",
            "high",
            "--config",
            "service_tier=priority",
            "--text",
            "hello",
        ])
        .unwrap();
        let Command::Session {
            action:
                Session::New {
                    workspace,
                    model,
                    effort,
                    speed,
                    permission,
                    configs,
                    message,
                    ..
                },
        } = parsed.command
        else {
            panic!("expected session new");
        };
        assert_eq!(workspace, "ws-1");
        assert_eq!(message.text.as_deref(), Some("hello"));
        let pairs = collect_configs(model, effort, speed, permission, configs);
        assert_eq!(
            pairs,
            vec![
                ConfigPair {
                    key: "model".into(),
                    value: "auto/gpt-6.2-sol".into()
                },
                ConfigPair {
                    key: "effort".into(),
                    value: "high".into()
                },
                ConfigPair {
                    key: "service_tier".into(),
                    value: "priority".into()
                },
            ]
        );
    }

    #[test]
    fn parses_session_config_legacy_and_multi_pair() {
        let legacy = Arguments::try_parse_from([
            "yi",
            "session",
            "config",
            "chat-1",
            "model",
            "auto/gpt-6.2-sol",
        ])
        .unwrap();
        let Command::Session {
            action: Session::Config { options, .. },
        } = legacy.command
        else {
            panic!("expected session config");
        };
        assert_eq!(
            options.resolve().unwrap(),
            vec![ConfigPair {
                key: "model".into(),
                value: "auto/gpt-6.2-sol".into()
            }]
        );

        let multi = Arguments::try_parse_from([
            "yi",
            "session",
            "config",
            "chat-1",
            "model=auto/gpt-6.2-sol",
            "reasoning_effort=high",
            "--speed",
            "priority",
        ])
        .unwrap();
        let Command::Session {
            action: Session::Config { options, .. },
        } = multi.command
        else {
            panic!("expected session config");
        };
        assert_eq!(
            options.resolve().unwrap(),
            vec![
                ConfigPair {
                    key: "model".into(),
                    value: "auto/gpt-6.2-sol".into()
                },
                ConfigPair {
                    key: "speed".into(),
                    value: "priority".into()
                },
                ConfigPair {
                    key: "reasoning_effort".into(),
                    value: "high".into()
                },
            ]
        );
    }

    #[test]
    fn strips_static_and_dynamic_cli_prompt_prefix() {
        let legacy = "[yi-code CLI]\n旧版提示\n[/yi-code CLI]\n\n实际消息";
        assert_eq!(user_text(legacy), "实际消息");

        let host = HostContext {
            executable: PathBuf::from("yi.exe"),
            data_dir: PathBuf::from("data"),
            workspace: "ws-42".into(),
            session: "chat-99".into(),
            persona_section: None,
            skills: None,
            tools: None,
        }
        .with_persona_section("[Bot 角色设定]\n当前身份：秘书\n回答简洁直接。");
        let prefixed = format!("{}你好世界", host.prompt_prefix("当前项目记忆"));
        assert!(prefixed.contains("当前项目记忆"));
        assert!(prefixed.contains("[Bot 角色设定]"));
        assert!(prefixed.contains("workspace_id=ws-42"));
        assert!(prefixed.contains("session_id=chat-99"));
        assert!(prefixed.contains("YI_CODE_CLI"));
        assert_eq!(user_text(&prefixed), "你好世界");
        assert!(prefixed.contains("yi_skill_read"));
        let mut host = host;
        host.set_capabilities(Some(Vec::new()), Some(vec!["memory".into()]));
        assert!(!host.instructions(None).contains("yi_skill_read"));
        let (_, args, environment) = host.mcp_command().unwrap();
        assert_eq!(args, [background::MCP_FLAG]);
        assert_eq!(environment[SESSION_ID], "chat-99");
        assert_eq!(environment[SKILLS], "[]");
        assert_eq!(environment[TOOLS], r#"["memory"]"#);
        assert_eq!(user_text("普通消息"), "普通消息");
    }

    #[test]
    fn parses_script_cli_subcommands() {
        let add = Arguments::try_parse_from([
            "yi",
            "script",
            "add",
            "--name",
            "构建",
            "--command",
            "cargo build --release",
            "--description",
            "编译发行版",
            "--workspace",
            "ws-1",
        ])
        .unwrap();
        assert!(matches!(
            add.command,
            Command::Script {
                action: Script::Add {
                    ref name,
                    ref command,
                    ref description,
                    workspace: Some(ref ws),
                }
            } if name == "构建"
                && command == "cargo build --release"
                && description == "编译发行版"
                && ws == "ws-1"
        ));

        let run = Arguments::try_parse_from(["yi", "script", "run", "构建", "--activate"]).unwrap();
        assert!(matches!(
            run.command,
            Command::Script {
                action: Script::Run {
                    ref script,
                    workspace: None,
                    activate: true,
                }
            } if script == "构建"
        ));
    }

    #[test]
    fn default_data_dir_resolves_override_legacy_and_local_appdata() {
        let temp = tempfile::tempdir().unwrap();
        let empty_legacy = temp.path().join("empty-data");
        std::fs::create_dir_all(&empty_legacy).unwrap();

        let populated_legacy = temp.path().join("legacy-data");
        std::fs::create_dir_all(populated_legacy.join("library")).unwrap();
        std::fs::write(
            populated_legacy.join("library").join("workspace.json"),
            "{}",
        )
        .unwrap();

        assert_eq!(
            resolve_default_data_dir(
                Some(r"D:\custom\yi-data".into()),
                Some(populated_legacy.clone()),
                Some(r"C:\Users\demo\AppData\Local".into()),
                || unreachable!(),
            ),
            PathBuf::from(r"D:\custom\yi-data"),
        );
        assert_eq!(
            resolve_default_data_dir(
                Some("".into()),
                Some(populated_legacy.clone()),
                Some(r"C:\Users\demo\AppData\Local".into()),
                || unreachable!(),
            ),
            populated_legacy,
        );
        assert_eq!(
            resolve_default_data_dir(
                Some("".into()),
                Some(empty_legacy),
                Some(r"C:\Users\demo\AppData\Local".into()),
                || unreachable!(),
            ),
            PathBuf::from(r"C:\Users\demo\AppData\Local")
                .join("yi-code")
                .join("data"),
        );
        assert_eq!(
            resolve_default_data_dir(None, None, None, || PathBuf::from(r"C:\Known\Local")),
            PathBuf::from(r"C:\Known\Local")
                .join("yi-code")
                .join("data"),
        );
        let known = local_app_data_known_folder();
        assert!(known.is_absolute() && known.is_dir());
    }

    #[test]
    fn parses_panel_browser_subcommands() {
        let open = Arguments::try_parse_from(["yi", "panel", "open", "browser"]).unwrap();
        assert!(matches!(
            open.command,
            Command::Panel {
                action: Panel::Open {
                    panel: PanelName::Browser
                }
            }
        ));

        let close = Arguments::try_parse_from(["yi", "panel", "close", "browser"]).unwrap();
        assert!(matches!(
            close.command,
            Command::Panel {
                action: Panel::Close {
                    panel: PanelName::Browser
                }
            }
        ));
    }

    #[test]
    fn parses_schedule_subcommands() {
        let save = Arguments::try_parse_from([
            "yi",
            "--json",
            "schedule",
            "save",
            "--name",
            "工作日晨报",
            "--cron",
            "0 9 * * 1-5",
            "--agent",
            "codex",
            "--workspace",
            "scratch",
            "--text",
            "总结昨日提交",
            "--reuse-session",
            "true",
            "--catch-up",
            "false",
        ])
        .unwrap();
        assert!(save.command.background_capable());
        let Command::Schedule {
            action: Schedule::Save(args),
        } = save.command
        else {
            panic!("expected schedule save");
        };
        assert_eq!(args.name.as_deref(), Some("工作日晨报"));
        assert_eq!(args.cron.as_deref(), Some("0 9 * * 1-5"));
        assert_eq!(args.workspace.as_deref(), Some("scratch"));
        assert_eq!(args.text.as_deref(), Some("总结昨日提交"));
        assert_eq!(args.reuse_session, Some(true));
        assert_eq!(args.catch_up, Some(false));

        // Conflicting schedule triggers must fail
        assert!(
            Arguments::try_parse_from([
                "yi", "schedule", "save", "--name", "冲突", "--daily", "09:00", "--every", "30",
            ])
            .is_err()
        );

        let list = Arguments::try_parse_from(["yi", "schedule", "list", "--enabled"]).unwrap();
        assert!(matches!(
            list.command,
            Command::Schedule {
                action: Schedule::List { enabled: true }
            }
        ));

        let id = Uuid::new_v4();
        let id_str = id.to_string();
        let run = Arguments::try_parse_from(["yi", "schedule", "run", &id_str]).unwrap();
        assert!(matches!(
            run.command,
            Command::Schedule {
                action: Schedule::Run { id: parsed }
            } if parsed == id
        ));
    }

    #[test]
    fn parses_since_cutoff_and_session_since_flags() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 20, 14, 30, 0)
            .single()
            .unwrap();
        assert_eq!(
            parse_since_cutoff("7d", now).unwrap(),
            now - ChronoDuration::days(7)
        );
        assert_eq!(
            parse_since_cutoff("24H", now).unwrap(),
            now - ChronoDuration::hours(24)
        );
        assert_eq!(
            parse_since_cutoff("30m", now).unwrap(),
            now - ChronoDuration::minutes(30)
        );
        assert_eq!(
            parse_since_cutoff("2w", now).unwrap(),
            now - ChronoDuration::weeks(2)
        );
        assert_eq!(
            parse_since_cutoff("2026-12-14", now).unwrap(),
            Local
                .with_ymd_and_hms(2026, 12, 14, 0, 0, 0)
                .single()
                .unwrap()
        );
        assert_eq!(
            parse_since_cutoff("2026-12-14 09:15", now).unwrap(),
            Local
                .with_ymd_and_hms(2026, 12, 14, 9, 15, 0)
                .single()
                .unwrap()
        );
        assert_eq!(
            parse_since_cutoff("2026-12-14T09:15:30+08:00", now).unwrap(),
            DateTime::parse_from_rfc3339("2026-12-14T09:15:30+08:00")
                .unwrap()
                .with_timezone(&Local)
        );
        for invalid in ["", "   ", "0d", "-1d", "7x", "999999d", "not-a-time"] {
            assert!(
                parse_since_cutoff(invalid, now).is_err(),
                "expected invalid since: {invalid:?}"
            );
        }

        let list = Arguments::try_parse_from(["yi", "session", "list", "--since", "7d"]).unwrap();
        assert!(matches!(
            list.command,
            Command::Session {
                action: Session::List {
                    since: Some(ref value),
                    ..
                }
            } if value == "7d"
        ));
        let read = Arguments::try_parse_from([
            "yi",
            "session",
            "read",
            "chat-1",
            "--limit",
            "50",
            "--since",
            "2026-12-14",
        ])
        .unwrap();
        assert!(matches!(
            read.command,
            Command::Session {
                action: Session::Read {
                    ref id,
                    limit: 50,
                    since: Some(ref value),
                    search: None,
                }
            } if id == "chat-1" && value == "2026-12-14"
        ));
        let mark_read =
            Arguments::try_parse_from(["yi", "session", "mark-read", "chat-1"]).unwrap();
        assert!(mark_read.command.background_capable());
        assert!(matches!(
            mark_read.command,
            Command::Session {
                action: Session::MarkRead { ref id }
            } if id == "chat-1"
        ));
    }

    #[test]
    fn parses_group_create_host_and_config_preferences() {
        let parsed = Arguments::try_parse_from([
            "yi",
            "group",
            "create",
            "ws-1",
            "--name",
            "架构讨论",
            "--agent",
            "antigravity",
            "--member",
            "主持",
            "--host",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Group {
                action: Group::Create {
                    ref workspace,
                    ref name,
                    agent: Some(ProviderName::Antigravity),
                    bot: None,
                    member: Some(ref member),
                    host: true,
                }
            } if workspace == "ws-1" && name == "架构讨论" && member == "主持"
        ));

        let pairs = ConfigOptions::from_preferences(
            Some("gemini-4-neon".into()),
            Some("high".into()),
            Some("fast".into()),
        )
        .resolve()
        .unwrap();
        assert_eq!(
            pairs,
            vec![
                ConfigPair {
                    key: "model".into(),
                    value: "gemini-4-neon".into()
                },
                ConfigPair {
                    key: "effort".into(),
                    value: "high".into()
                },
                ConfigPair {
                    key: "speed".into(),
                    value: "fast".into()
                },
            ]
        );
    }
}
