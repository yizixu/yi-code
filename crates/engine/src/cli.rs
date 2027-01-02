use crate::extensions::{ExtensionSelection, Extensions, Transport};
use crate::i18n::t;
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, TimeZone};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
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
pub mod cloud;
pub mod desktop;
pub mod fleet;
pub mod ipc;
use ipc::ServerStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::ServerOptions;
pub mod mcp;

#[derive(Parser)]
#[command(name = "yi", version = crate::VERSION, about = "Control a yi-code workbench or standalone engine")]
pub struct Arguments {
    /// Local application data directory (defaults to YI_CODE_DATA_DIR or app data directory)
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,
    /// Connect to a paired host by name or stable host ID
    #[arg(
        long,
        global = true,
        value_name = "DEVICE",
        allow_hyphen_values = true,
        conflicts_with = "data_dir"
    )]
    pub cloud: Option<String>,
    /// Originating session ID when calling from a shared managed runtime
    #[arg(long = "caller-session", global = true, value_name = "SESSION_ID")]
    pub caller_session: Option<String>,
    /// Output machine-readable JSON response
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Command {
    /// Start the standalone session engine
    Serve(ServeOptions),
    /// Pair computers and phones, manage hosts and revoke individual devices
    Host {
        #[command(subcommand)]
        action: cloud::Action,
    },
    /// Delegate work to a paired host
    Fleet {
        #[command(subcommand)]
        action: fleet::Action,
    },
    /// Start the yi-code stdio server or manage workbench MCP servers
    Mcp {
        #[command(subcommand)]
        action: Option<Mcp>,
    },
    /// List, read, create, install, export, or remove workbench skills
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
    /// Read, write, or control system flowcharts in the right-side panel
    #[command(visible_alias = "flowchart")]
    Flow {
        #[command(subcommand)]
        action: Flow,
    },
    /// List available editors or open a workspace in an editor
    Editor {
        #[command(subcommand)]
        action: Editor,
    },
}

#[derive(clap::Args, Serialize, Deserialize)]
pub struct ServeOptions {
    /// Share this engine through the relay configured in relay.json while it is running
    #[arg(
        long,
        value_name = "DEVICE",
        allow_hyphen_values = true,
        conflicts_with = "cloud"
    )]
    pub share: Option<String>,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Mcp {
    /// Register and enable a stdio or Streamable HTTP server from a regular terminal
    #[command(group(clap::ArgGroup::new("transport").required(true).args(["command", "url"])))]
    Create {
        name: String,
        /// Executable for a local stdio server
        #[arg(long)]
        command: Option<String>,
        /// One command argument, repeat in order
        #[arg(
            long = "arg",
            value_name = "ARG",
            conflicts_with = "url",
            allow_hyphen_values = true
        )]
        args: Vec<String>,
        /// Environment variable for the command, repeat for each variable
        #[arg(
            long,
            conflicts_with = "url",
            num_args = 2,
            value_names = ["NAME", "VALUE"],
            allow_hyphen_values = true
        )]
        env: Vec<String>,
        /// Streamable HTTP endpoint
        #[arg(long)]
        url: Option<String>,
        /// HTTP header, repeat for each header
        #[arg(
            long = "header",
            conflicts_with = "command",
            num_args = 2,
            value_names = ["NAME", "VALUE"],
            allow_hyphen_values = true
        )]
        headers: Vec<String>,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Skill {
    #[command(about = "List available skills and when to use them")]
    List,
    #[command(about = "Read SKILL.md and list the skill directory and resources")]
    Read { name: String },
    /// Create a workbench skill from a Markdown body in a regular terminal
    #[command(group(clap::ArgGroup::new("body").required(true).args(["text", "file"])))]
    Create {
        name: String,
        /// Describe when to use this skill
        #[arg(long)]
        description: String,
        /// Markdown body without YAML frontmatter
        #[arg(long, allow_hyphen_values = true)]
        text: Option<String>,
        /// UTF-8 file containing the Markdown body without YAML frontmatter
        #[arg(long)]
        file: Option<PathBuf>,
    },
    #[command(
        about = "Install a local .md file or directory containing SKILL.md and its resources"
    )]
    Install { source: PathBuf },
    #[command(
        about = "Export the complete skill to a new directory, or just SKILL.md to a .md file"
    )]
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

/// Extensions mounted on a new session; omit all three to mount nothing
#[derive(clap::Args, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionArgs {
    #[arg(
        long,
        value_name = "NAMES",
        help = "Comma-separated skill names to mount, all, or none (built-in skills add the tool groups they need)"
    )]
    pub skills: Option<String>,
    #[arg(
        long,
        value_name = "NAMES",
        help = "Comma-separated MCP server names to mount, all, or none"
    )]
    pub mcp_servers: Option<String>,
    #[arg(
        long,
        value_name = "GROUPS",
        help = "MCP tool groups (workspace,session,bot,group,schedule,memory,fleet), all, or none"
    )]
    pub tools: Option<String>,
}

impl ExtensionArgs {
    pub fn is_empty(&self) -> bool {
        self.skills.is_none() && self.mcp_servers.is_none() && self.tools.is_none()
    }
}

/// Names to mount or unmount; each value may be one name, a comma-separated list, or all
#[derive(clap::Args, Clone, Default, Serialize, Deserialize)]
#[group(required = true, multiple = true)]
#[serde(default)]
pub struct ExtensionNames {
    /// Skill name (repeatable)
    #[arg(long = "skill", value_name = "NAME")]
    pub skills: Vec<String>,
    /// MCP server name (repeatable)
    #[arg(long = "mcp", value_name = "NAME")]
    pub mcp_servers: Vec<String>,
    /// MCP tool group: workspace, session, bot, group, schedule, memory or fleet (repeatable)
    #[arg(long = "tool", value_name = "GROUP")]
    pub tools: Vec<String>,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum SessionExtensions {
    /// Show the skills, MCP servers, and tool groups mounted on a session
    List { id: String },
    /// Mount skills, MCP servers, or tool groups (built-in skills add the tool groups they need; applied before the next message)
    Add {
        id: String,
        #[command(flatten)]
        names: ExtensionNames,
    },
    /// Unmount skills, MCP servers, or tool groups (applied before the next message)
    Remove {
        id: String,
        #[command(flatten)]
        names: ExtensionNames,
    },
    /// Unmount everything and keep the empty custom selection
    Clear { id: String },
    /// Drop the custom selection and follow the Bot defaults again (regular sessions mount nothing)
    Reset { id: String },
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
    /// Subscribe to changes of a group chat and its member states
    WatchGroup { id: Uuid },
    /// Watch the project directory, one workspace's session list, or all lists
    WatchList {
        #[arg(long)]
        workspace: Option<String>,
        /// Watch all workspaces and their active and archived session lists
        #[arg(long, conflicts_with_all = ["workspace", "archived"])]
        all: bool,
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
        #[command(flatten)]
        #[serde(default)]
        extensions: ExtensionArgs,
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
    /// List or change the skills, MCP servers, and tool groups mounted on a session
    Extensions {
        #[command(subcommand)]
        action: SessionExtensions,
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
        #[arg(
            long,
            help = "Comma-separated skill names, all, or none (built-in skills add the tool groups they need)"
        )]
        skills: Option<String>,
        #[arg(long, help = "Comma-separated MCP server names, all, or none")]
        mcp_servers: Option<String>,
        #[arg(
            long,
            help = "MCP tool groups (workspace,session,bot,group,schedule,memory,fleet), all, or none"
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
    /// Set by the host for a task received through the fleet tools.
    #[arg(skip)]
    #[serde(default)]
    pub delegated: bool,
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

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Flow {
    /// Read system flowchart pages, Mermaid source, and user edits
    #[command(visible_aliases = ["show", "get"])]
    Read {
        /// Target project workspace ID (defaults to caller or selected workspace)
        #[arg(long)]
        workspace: Option<String>,
        /// Filter to a single page by exact name or 1-based index
        #[arg(long)]
        page: Option<String>,
        /// Return only pages with changes relative to the baseline
        #[arg(long)]
        changes_only: bool,
    },
    /// Write one or more Mermaid flowcharts and open the right-side System Flow panel
    #[command(visible_aliases = ["save", "set"])]
    Write {
        /// Target project workspace ID (defaults to caller or selected workspace)
        #[arg(long)]
        workspace: Option<String>,
        /// Chart title when writing a single flowchart without a %% title line
        #[arg(long)]
        name: Option<String>,
        /// Optional source location hint (e.g. src/main.rs:10)
        #[arg(long)]
        source: Option<String>,
        /// Mermaid flowchart text or markdown containing ```mermaid blocks
        #[arg(long, required_unless_present = "file", conflicts_with = "file")]
        text: Option<String>,
        /// Read UTF-8 Mermaid flowchart input from a file, or - for stdin
        #[arg(long)]
        #[serde(skip)]
        file: Option<PathBuf>,
        /// Replace all existing flowchart pages instead of merging by page name
        #[arg(long)]
        replace: bool,
        /// Do not automatically open the right-side System Flow panel
        #[arg(long)]
        no_open: bool,
    },
    /// Switch the active flowchart page and open the right-side System Flow panel
    #[command(visible_alias = "open")]
    Select {
        /// Target project workspace ID (defaults to caller or selected workspace)
        #[arg(long)]
        workspace: Option<String>,
        /// Page name or 1-based index (omit to just open the System Flow panel)
        #[arg(long)]
        page: Option<String>,
    },
    /// Delete a flowchart page or clear all flowchart pages for the workspace
    #[command(visible_alias = "remove")]
    Delete {
        /// Target project workspace ID (defaults to caller or selected workspace)
        #[arg(long)]
        workspace: Option<String>,
        /// Page name or 1-based index (defaults to the active page)
        #[arg(long, conflicts_with = "all")]
        page: Option<String>,
        /// Delete all saved flowchart pages for the workspace
        #[arg(long)]
        all: bool,
    },
    /// Accept the current flowchart state as the new baseline for change tracking
    #[command(visible_alias = "accept")]
    Baseline {
        /// Target project workspace ID (defaults to caller or selected workspace)
        #[arg(long)]
        workspace: Option<String>,
    },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum PanelName {
    Files,
    Review,
    Terminal,
    SideChat,
    Browser,
    #[value(alias = "flow", alias = "flowchart")]
    SystemFlow,
}

pub const DATA_DIR: &str = "YI_CODE_DATA_DIR";
pub const SESSION_ID: &str = "YI_CODE_SESSION_ID";
pub const WORKSPACE_ID: &str = "YI_CODE_WORKSPACE_ID";
pub const CLI_PATH: &str = "YI_CODE_CLI";
pub const MANAGED_RUNTIME: &str = "YI_CODE_MANAGED";
pub(crate) const SKILLS_ENV: &str = "YI_CODE_SKILLS";
pub(crate) const TOOLS_ENV: &str = "YI_CODE_TOOLS";
const SKILLS: &str = SKILLS_ENV;
const TOOLS: &str = TOOLS_ENV;
const INSTRUCTIONS_EN: &str = "This session is managed by yi-code. Use enabled workbench tools as authorized by the user and leave approvals to the user. See `& $env:YI_CODE_CLI --help` for CLI help. System flowcharts in the right panel can be written, opened, and read with `& $env:YI_CODE_CLI flow --help`.";
const INSTRUCTIONS_ZH: &str = "本会话由 yi-code 托管。按用户授权使用已启用的工作台工具，审批交给用户。CLI 帮助见 `& $env:YI_CODE_CLI --help`。右侧系统流程图可通过 `& $env:YI_CODE_CLI flow --help` 写入展示并读取用户变更。";

#[derive(Clone, Serialize, Deserialize)]
pub struct HostContext {
    executable: PathBuf,
    data_dir: PathBuf,
    workspace: String,
    session: String,
    persona_section: Option<String>,
    pub(crate) extensions: ExtensionSelection,
    #[serde(skip)]
    pub(crate) refresh_prompt: bool,
    #[serde(skip)]
    pub(crate) servers: Vec<(String, Transport)>,
    #[serde(skip)]
    pub(crate) skill_summaries: Vec<crate::skills::Skill>,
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
            extensions: ExtensionSelection::default(),
            refresh_prompt: false,
            servers: Vec::new(),
            skill_summaries: Vec::new(),
        })
    }

    pub fn with_persona_section(mut self, section: impl Into<String>) -> Self {
        let section = section.into();
        if !section.trim().is_empty() {
            self.persona_section = Some(section);
        }
        self
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }

    // Server environment values stay out of the worker handoff.
    pub fn prepare_extensions(&mut self) -> Result<()> {
        self.servers.clear();
        self.skill_summaries.clear();
        if self.extensions.count() == 0 {
            return Ok(());
        }
        let config = Extensions::load(&self.data_dir)?;
        let skills: Vec<_> = self.extensions.skills.iter().cloned().collect();
        self.skill_summaries = config.enabled_skills(&self.data_dir, Some(&skills))?;
        if !self.skill_summaries.is_empty() || !self.extensions.tools.is_empty() {
            self.servers
                .push(("yi-code".into(), self.workbench_server()?));
        }
        self.servers.extend(
            config
                .mcp_servers
                .into_iter()
                .filter(|(name, server)| {
                    server.enabled && self.extensions.mcp_servers.contains(name)
                })
                .map(|(name, server)| (name, server.transport)),
        );
        Ok(())
    }

    fn workbench_server(&self) -> Result<Transport> {
        Ok(Transport::Stdio {
            command: std::env::current_exe()?
                .into_os_string()
                .into_string()
                .map_err(|_| {
                    anyhow::anyhow!(t(
                        "Background process path cannot be passed to the agent",
                        "后台进程路径无法传给智能体"
                    ))
                })?,
            args: vec![background::MCP_FLAG.into()],
            env: self.environment(),
        })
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
        let skills: Vec<_> = self.skill_summaries.iter().map(|s| &s.name).collect();
        env.insert(SKILLS.to_owned(), json!(skills).to_string());
        env.insert(TOOLS.to_owned(), json!(self.extensions.tools).to_string());
        env
    }

    pub fn configure(&self, command: &mut std::process::Command) {
        command.envs(self.environment());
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
        if !self.skill_summaries.is_empty() {
            parts.push(
                t(
                    "Read and follow matching or explicitly named [skill:name] skills via yi_skill_read (CLI: skill read <name>). Resolve paths from the skill directory. Currently available skills:",
                    "用 yi_skill_read（CLI：skill read <名称>）读取并遵循匹配任务或用户点名的 [skill:名称]，相对路径以技能目录为准。当前可用技能：",
                )
                .into(),
            );
            parts.push(
                self.skill_summaries
                    .iter()
                    .map(|skill| {
                        format!(
                            "- {}: {}",
                            skill.name,
                            skill.description.replace(['\n', '\r'], " ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        if let Some(section) = memory
            && !section.trim().is_empty()
        {
            parts.push(section.trim().to_owned());
        }
        parts.join("\n\n")
    }

    pub(crate) fn prompt_needed(&self, previous: Option<&str>) -> bool {
        // Match the complete instructions, including the end of the skill list.
        let Some(prefix) = previous else { return true };
        let expected = format!("[yi-code CLI]\n{}", self.instructions(None));
        !prefix.strip_prefix(&expected).is_some_and(|tail| {
            tail.starts_with("\n[/yi-code CLI]")
                || tail
                    .strip_prefix("\n\n")
                    .is_some_and(|section| section.starts_with(crate::memory::prompt_heading()))
        })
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

static CALLER_SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn set_caller_session(session_id: String) -> Result<()> {
    let trimmed = session_id.trim();
    ensure!(
        !trimmed.is_empty(),
        t(
            "Caller session ID cannot be empty",
            "调用方会话 ID 不能为空"
        )
    );
    let _ = CALLER_SESSION.set(trimmed.to_owned());
    Ok(())
}

pub fn active_session_id() -> Option<String> {
    CALLER_SESSION.get().cloned().or_else(|| {
        std::env::var(SESSION_ID)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
}

pub fn is_managed_runtime() -> bool {
    active_session_id().is_some()
        || std::env::var_os(MANAGED_RUNTIME).is_some_and(|v| !v.is_empty())
}

pub fn ensure_managed_caller_identified() -> Result<()> {
    if is_managed_runtime() && active_session_id().is_none() {
        bail!(t(
            "Shared runtime requires --caller-session <SESSION_ID> (see session_id in [yi-code CLI])",
            "共享运行时中请传入 --caller-session <SESSION_ID>（见 [yi-code CLI] 中的 session_id）",
        ));
    }
    Ok(())
}

fn read_library_snapshot(dir: &Path) -> Option<crate::store::Library> {
    let path = dir.join("library").join("workspace.json");
    path.is_file()
        .then(|| crate::command::read_json(&path).ok())
        .flatten()
}

fn identity_for_dir(dir: Option<&Path>) -> Value {
    let session_id = active_session_id();
    let workspace_id = std::env::var(WORKSPACE_ID)
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let (dir, sid) = (dir?, session_id.as_deref()?);
            if let Ok(info) = Client::local(dir.to_owned()).request(
                Command::Session {
                    action: Session::Show { id: sid.to_owned() },
                },
                false,
            ) && let Some(ws) = info["workspace_id"].as_str()
                && !ws.is_empty()
            {
                return Some(ws.to_owned());
            }
            read_library_snapshot(dir)?
                .session_workspace(sid)
                .map(|(_, ws, _)| ws.id.clone())
        });
    json!({"session_id": session_id, "workspace_id": workspace_id})
}

pub fn identity() -> Value {
    identity_for_dir(None)
}

fn selection(key: &str) -> Result<Option<Vec<String>>> {
    std::env::var_os(key)
        .map(|raw| {
            serde_json::from_str(&raw.to_string_lossy())
                .with_context(|| crate::tf!("Invalid {key} list", "无效的 {key} 列表"))
        })
        .transpose()
}

fn mounted_session_skills(dir: &Path, session_id: &str) -> Result<Vec<String>> {
    if let Ok(mounted) = Client::local(dir.to_owned()).request(
        Command::Session {
            action: Session::Extensions {
                action: SessionExtensions::List {
                    id: session_id.to_owned(),
                },
            },
        },
        false,
    ) && let Some(skills) = mounted["skills"].as_array()
    {
        return Ok(skills
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect());
    }
    let library = read_library_snapshot(dir).context(t(
        "Failed to resolve mounted skills for caller session",
        "无法解析当前会话已挂载的技能列表",
    ))?;
    ensure!(
        library.session_workspace(session_id).is_some(),
        t("Current session not found", "找不到当前会话")
    );
    Ok(library
        .session_extensions(session_id)
        .skills
        .into_iter()
        .collect())
}

fn require_user_terminal() -> Result<()> {
    ensure!(
        !is_managed_runtime(),
        t(
            "Run skill and MCP management commands in a regular terminal",
            "请在普通终端中执行技能和 MCP 管理命令"
        )
    );
    Ok(())
}

fn named_values(fields: Vec<String>) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    let mut fields = fields.into_iter();
    while let Some(name) = fields.next() {
        let value = fields.next().context(t("Missing value", "缺少值"))?;
        ensure!(
            values.insert(name, value).is_none(),
            t(
                "Duplicate environment variable or header",
                "环境变量或请求头名称重复"
            )
        );
    }
    Ok(values)
}

fn mcp_command(dir: &Path, action: Mcp) -> Result<Value> {
    require_user_terminal()?;
    let Mcp::Create {
        name,
        command,
        args,
        env,
        url,
        headers,
    } = action;
    let transport = match (command, url) {
        (Some(command), None) => Transport::Stdio {
            command: command.trim().to_owned(),
            args,
            env: named_values(env)?,
        },
        (None, Some(url)) => Transport::Http {
            url: url.trim().to_owned(),
            headers: named_values(headers)?,
        },
        _ => bail!(t(
            "Specify either --command or --url",
            "请在 --command 和 --url 中选择一项"
        )),
    };
    let kind = transport.kind();
    Extensions::update(dir, |config| config.create_server(name.clone(), transport))?;
    Ok(json!({"name": name, "type": kind, "enabled": true}))
}

fn skill_command(dir: &Path, action: Skill) -> Result<Value> {
    use crate::skills;
    if !matches!(action, Skill::List | Skill::Read { .. }) {
        require_user_terminal()?;
    }
    let selected = match selection(SKILLS)? {
        Some(names) => Some(names),
        None => match active_session_id() {
            Some(id) => Some(mounted_session_skills(dir, &id)?),
            None => None,
        },
    };
    let enabled = |name: &str| {
        selected
            .as_ref()
            .is_none_or(|names| names.iter().any(|n| n == name))
    };
    match action {
        Skill::List => Ok(json!(match selected {
            Some(names) => Extensions::load(dir)?.enabled_skills(dir, Some(&names))?,
            None => skills::list(dir)?,
        })),
        Skill::Read { name } => {
            ensure!(
                enabled(&name)
                    && (selected.is_none()
                        || !Extensions::load(dir)?.disabled_skills.contains(&name)),
                t(
                    "This skill is not mounted in the current session",
                    "当前会话未挂载此技能"
                )
            );
            Ok(json!(skills::document(dir, &name)?))
        }
        Skill::Create {
            name,
            description,
            text,
            file,
        } => {
            let body = match file {
                Some(path) => read_task_file(&path)?,
                None => text.unwrap_or_default(),
            };
            ensure!(
                !body.trim().is_empty(),
                t("Skill body cannot be empty", "技能正文不能为空")
            );
            let content = format!(
                "---\nname: {}\ndescription: {}\n---\n\n{body}",
                json!(name),
                json!(description)
            );
            Ok(json!(skills::create(dir, &content)?))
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

impl Command {
    fn is_watch(&self) -> bool {
        matches!(
            self,
            Command::Session {
                action: Session::Watch { .. }
                    | Session::WatchGroup { .. }
                    | Session::WatchList { .. }
            }
        )
    }
}

impl Request {
    fn new(command: Command) -> Self {
        Self {
            command,
            sender: active_session_id(),
        }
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

/// 连接目标由调用方显式选择。云端请求只能访问主机主动共享的工作台。
#[derive(Clone)]
pub enum Client {
    Local(PathBuf),
    Cloud(cloud::Device),
}

impl Client {
    pub fn local(dir: PathBuf) -> Self {
        Self::Local(dir)
    }

    pub fn cloud(device: String) -> Result<Self> {
        Ok(Self::Cloud(cloud::Device::new(
            device,
            &default_data_dir(),
        )?))
    }

    pub fn cloud_device(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Cloud(device) => Some(&device.host.name),
        }
    }

    pub fn cloud_id(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Cloud(device) => Some(&device.host.id),
        }
    }

    pub fn cached(&self, command: &Command) -> Option<Value> {
        match self {
            Self::Local(_) => None,
            Self::Cloud(device) => device.cached(command),
        }
    }

    pub fn call(&self, command: Command) -> Result<Value> {
        ensure_managed_caller_identified()?;
        match (self, command) {
            (Self::Local(dir), Command::Host { action }) => cloud::run(dir, action),
            (Self::Local(dir), Command::Fleet { action }) => fleet::run(dir, action),
            (Self::Local(dir), Command::Skill { action }) => skill_command(dir, action),
            (
                Self::Local(dir),
                Command::Mcp {
                    action: Some(action),
                },
            ) => mcp_command(dir, action),
            (Self::Local(dir), Command::Whoami) => Ok(identity_for_dir(Some(dir))),
            (_, command) => self.request(command, true),
        }
    }

    /// 连接窗口只向已运行的宿主发送命令。
    pub fn call_connected(&self, command: Command) -> Result<Value> {
        self.request(command, false)
    }

    fn request(&self, command: Command, allow_start: bool) -> Result<Value> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(self.request_async(command, allow_start))
    }

    async fn request_async(&self, command: Command, allow_start: bool) -> Result<Value> {
        match self {
            Self::Local(dir) => dispatch(dir, command, allow_start).await,
            Self::Cloud(device) => device.request(command).await,
        }
    }

    pub fn watch(&self, action: Session, on_event: impl FnMut(Value) -> Result<()>) -> Result<()> {
        ensure_managed_caller_identified()?;
        self.watch_until(action, on_event, std::future::pending())
    }

    /// 收到停止信号或所有发送端释放时断开订阅，包括仍在等待首帧的连接。
    pub fn watch_connected(
        &self,
        action: Session,
        stop: async_channel::Receiver<()>,
        on_event: impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        self.watch_until(action, on_event, async {
            let _ = stop.recv().await;
        })
    }

    fn watch_until(
        &self,
        action: Session,
        on_event: impl FnMut(Value) -> Result<()>,
        stop: impl Future<Output = ()>,
    ) -> Result<()> {
        let subscription = async {
            let command = Command::Session { action };
            ensure!(
                command.is_watch(),
                t("Expected a subscription command", "需要订阅命令")
            );
            match self {
                Self::Cloud(device) => device.watch(command, on_event).await,
                Self::Local(dir) => {
                    let pipe = pipe_name(dir)?;
                    let request = Request::new(command);
                    let (stream, reply) = timeout(DEADLINE, async {
                        let mut stream = open_request(&pipe, &request, None).await?;
                        let reply = read_packet(&mut stream).await?;
                        Result::<_>::Ok((stream, reply))
                    })
                    .await
                    .context(ErrorCode::Timeout.message(t(
                        "Timed out waiting for initial session snapshot",
                        "等待会话首份快照超时",
                    )))??;
                    watch_stream(stream, reply, on_event).await
                }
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
}

async fn watch_stream(
    mut stream: impl AsyncReadExt + AsyncWriteExt + Unpin,
    mut reply: Reply,
    mut on_event: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    loop {
        on_event(reply.map_err(anyhow::Error::new)?)?;
        // 消费完才确认，慢客户端等待期间只保留最新的待发快照。
        stream.write_u8(1).await?;
        stream.flush().await?;
        reply = read_packet(&mut stream).await.context(
            ErrorCode::Disconnected
                .message(t("Session subscription disconnected", "会话订阅已断开")),
        )?;
    }
}

/// --file 和 --attach 从调用端读取。项目与工作树路径留给宿主解析。
fn prepare_inputs(command: &mut Command) -> Result<Vec<PathBuf>> {
    match command {
        Command::Session {
            action: Session::New { message, .. } | Session::Send { message, .. },
        } => {
            if let Some(path) = message.file.take() {
                message.text = Some(read_task_file(&path)?);
            }
            return Ok(std::mem::take(&mut message.attach));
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
        Command::Flow {
            action: Flow::Write { text, file, .. },
        } => {
            if let Some(path) = file.take() {
                let raw = if path == Path::new("-") {
                    const LIMIT: u64 = 1024 * 1024;
                    let mut buf = String::new();
                    std::io::stdin().take(LIMIT + 1).read_to_string(&mut buf)?;
                    ensure!(
                        buf.len() as u64 <= LIMIT,
                        t("Flowchart input exceeds 1 MiB", "流程图输入超过 1 MiB")
                    );
                    buf.strip_prefix('\u{feff}').unwrap_or(&buf).to_owned()
                } else {
                    read_task_file(&path)?
                };
                *text = Some(raw);
            }
        }
        _ => {}
    }
    Ok(Vec::new())
}

async fn dispatch(dir: &Path, mut command: Command, allow_start: bool) -> Result<Value> {
    let paths = prepare_inputs(&mut command)?;
    let mut staged = Vec::new();
    if !paths.is_empty()
        && let Command::Session {
            action: Session::New { message, .. } | Session::Send { message, .. },
        } = &mut command
    {
        (message.attachments, staged) =
            crate::attachment::stage_paths(&paths, &dir.join("attachments"))?;
    }
    dispatch_prepared(dir, command, allow_start, staged).await
}

async fn dispatch_prepared(
    dir: &Path,
    mut command: Command,
    allow_start: bool,
    staged: Vec<tempfile::TempDir>,
) -> Result<Value> {
    match &mut command {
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
    let pipe = pipe_name(dir)?;
    let wait = wait_duration(&command);
    let launch_dir =
        (allow_start && !command.is_watch() && command.background_capable()).then_some(dir);
    let request = Request::new(command);
    if wait.is_zero() {
        call_pipe(&pipe, &request, launch_dir, staged).await
    } else {
        wait_for_reply(&pipe, &request, launch_dir, wait).await
    }
}

fn wait_duration(command: &Command) -> Duration {
    match command {
        Command::Session {
            action: Session::Wait { timeout, .. },
        }
        | Command::Group {
            action: Group::Wait { timeout, .. },
        } => Duration::from_secs(u64::from(*timeout)),
        _ => Duration::ZERO,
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
    mut staged: Vec<tempfile::TempDir>,
) -> Result<Value> {
    timeout(DEADLINE, async {
        let mut stream = open_request(pipe, request, launch_dir).await?;
        // 写完后即使共享关闭、任务取消或丢失回执，宿主也可能已保存消息。
        for directory in &mut staged {
            directory.disable_cleanup(true);
        }
        let reply: Reply = read_packet(&mut stream).await?;
        if reply.is_err() {
            for directory in &mut staged {
                directory.disable_cleanup(false);
            }
        }
        stream.write_u8(1).await?;
        reply.map_err(anyhow::Error::new)
    })
    .await
    .context(ErrorCode::Timeout.message(t(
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
    if !request.command.is_watch() {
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
            let error = Client::local(dir.path().to_owned())
                .call_connected(command)
                .unwrap_err();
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
            Client::local(data_dir).call_connected(Command::Project {
                action: Project::Add {
                    path: "project".into(),
                    name: None,
                },
            })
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
                let action = Session::Watch {
                    id: "session".into(),
                    history: false,
                };
                let result = Client::local(data_dir).watch_connected(action, stopped, |snapshot| {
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
    fn mcp_create_rejects_mixed_transport_options() {
        for options in [
            &["--command", "cmd", "--header", "X-Test", "value"][..],
            &["--url", "https://example.org", "--env", "LANG", "zh"],
            &["--url", "https://example.org", "--arg", "-y"],
            &["--url", "https://example.org", "--command", "cmd"],
        ] {
            let args = ["yi", "mcp", "create", "demo"]
                .into_iter()
                .chain(options.iter().copied());
            assert!(Arguments::try_parse_from(args).is_err(), "{options:?}");
        }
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
    fn parses_session_extension_arguments() {
        let parsed = Arguments::try_parse_from([
            "yi",
            "session",
            "new",
            "ws-1",
            "--agent",
            "codex",
            "--skills",
            "yi-code,yi-advisor",
            "--mcp-servers",
            "none",
            "--tools",
            "all",
        ])
        .unwrap();
        let Command::Session {
            action: Session::New { extensions, .. },
        } = parsed.command
        else {
            panic!("expected session new");
        };
        assert_eq!(extensions.skills.as_deref(), Some("yi-code,yi-advisor"));
        assert_eq!(extensions.mcp_servers.as_deref(), Some("none"));
        assert_eq!(extensions.tools.as_deref(), Some("all"));
        assert!(!extensions.is_empty());

        let parsed = Arguments::try_parse_from([
            "yi",
            "session",
            "extensions",
            "add",
            "chat-1",
            "--skill",
            "yi-code",
            "--skill",
            "yi-advisor",
            "--mcp",
            "files",
            "--tool",
            "memory",
        ])
        .unwrap();
        let Command::Session {
            action:
                Session::Extensions {
                    action: SessionExtensions::Add { id, names },
                },
        } = parsed.command
        else {
            panic!("expected session extensions add");
        };
        assert_eq!(id, "chat-1");
        assert_eq!(names.skills, ["yi-code", "yi-advisor"]);
        assert_eq!(names.mcp_servers, ["files"]);
        assert_eq!(names.tools, ["memory"]);

        for action in ["add", "remove"] {
            assert!(
                Arguments::try_parse_from(["yi", "session", "extensions", action, "chat-1"])
                    .is_err()
            );
        }
        for action in ["list", "clear", "reset"] {
            assert!(
                Arguments::try_parse_from(["yi", "session", "extensions", action, "chat-1"])
                    .is_ok()
            );
        }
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

        let data = tempfile::tempdir().unwrap();
        let mut host = HostContext {
            executable: PathBuf::from("yi.exe"),
            data_dir: data.path().to_owned(),
            workspace: "ws-42".into(),
            session: "chat-99".into(),
            persona_section: None,
            extensions: ExtensionSelection::default(),
            refresh_prompt: false,
            servers: Vec::new(),
            skill_summaries: Vec::new(),
        }
        .with_persona_section("[Bot 角色设定]\n当前身份：秘书\n回答简洁直接。");
        host.prepare_extensions().unwrap();
        let prefixed = format!("{}你好世界", host.prompt_prefix("当前项目记忆"));
        assert!(prefixed.contains("当前项目记忆"));
        assert!(prefixed.contains("[Bot 角色设定]"));
        assert!(prefixed.contains("workspace_id=ws-42"));
        assert!(prefixed.contains("session_id=chat-99"));
        assert!(prefixed.contains("YI_CODE_CLI"));
        assert_eq!(user_text(&prefixed), "你好世界");
        assert!(host.servers.is_empty());
        assert!(!prefixed.contains("yi_skill_read"));
        host.extensions.skills.insert("yi-code".into());
        host.prepare_extensions().unwrap();
        assert!(host.instructions(None).contains("yi_skill_read"));
        assert_eq!(host.skill_summaries.len(), 1);
        let previous = host.prompt_prefix(&format!("{}记忆", crate::memory::prompt_heading()));
        assert!(!host.prompt_needed(Some(&previous)));
        host.extensions.skills.clear();
        host.extensions.tools.insert("memory".into());
        host.prepare_extensions().unwrap();
        assert!(!host.instructions(None).contains("yi_skill_read"));
        assert!(host.prompt_needed(Some(&previous)));
        let Transport::Stdio {
            env: environment,
            args,
            ..
        } = &host.servers[0].1
        else {
            panic!()
        };
        assert_eq!(args.as_slice(), [background::MCP_FLAG]);
        assert_eq!(environment[SESSION_ID], "chat-99");
        assert_eq!(environment[SKILLS], "[]");
        assert_eq!(environment[TOOLS], r#"["memory"]"#);
        assert_eq!(user_text("普通消息"), "普通消息");
    }

    #[test]
    fn parses_global_caller_session_flag_before_or_after_subcommand() {
        let before =
            Arguments::try_parse_from(["yi", "--caller-session", "chat-42", "status"]).unwrap();
        assert_eq!(before.caller_session.as_deref(), Some("chat-42"));
        assert!(matches!(before.command, Command::Status));

        let after =
            Arguments::try_parse_from(["yi", "whoami", "--caller-session", "chat-77", "--json"])
                .unwrap();
        assert_eq!(after.caller_session.as_deref(), Some("chat-77"));
        assert!(after.json);
        assert!(matches!(after.command, Command::Whoami));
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

        let flow_panel = Arguments::try_parse_from(["yi", "panel", "open", "system-flow"]).unwrap();
        assert!(matches!(
            flow_panel.command,
            Command::Panel {
                action: Panel::Open {
                    panel: PanelName::SystemFlow
                }
            }
        ));
        let flow_alias = Arguments::try_parse_from(["yi", "panel", "open", "flow"]).unwrap();
        assert!(matches!(
            flow_alias.command,
            Command::Panel {
                action: Panel::Open {
                    panel: PanelName::SystemFlow
                }
            }
        ));
    }

    #[test]
    fn parses_flow_subcommands_and_background_capability() {
        let write = Arguments::try_parse_from([
            "yi",
            "--json",
            "flow",
            "write",
            "--name",
            "登录",
            "--source",
            "src/auth.rs:10",
            "--text",
            "A([开始]) --> B[完成]",
            "--replace",
            "--no-open",
        ])
        .unwrap();
        assert!(write.command.background_capable());
        assert!(matches!(
            write.command,
            Command::Flow {
                action: Flow::Write {
                    name: Some(ref n),
                    source: Some(ref s),
                    replace: true,
                    no_open: true,
                    ..
                }
            } if n == "登录" && s == "src/auth.rs:10"
        ));

        let read =
            Arguments::try_parse_from(["yi", "flowchart", "read", "--changes-only", "--page", "1"])
                .unwrap();
        assert!(read.command.background_capable());
        assert!(matches!(
            read.command,
            Command::Flow {
                action: Flow::Read {
                    page: Some(ref p),
                    changes_only: true,
                    ..
                }
            } if p == "1"
        ));

        let select = Arguments::try_parse_from(["yi", "flow", "select", "--page", "总览"]).unwrap();
        assert!(matches!(
            select.command,
            Command::Flow {
                action: Flow::Select {
                    page: Some(ref p),
                    ..
                }
            } if p == "总览"
        ));

        let delete = Arguments::try_parse_from(["yi", "flow", "delete", "--all"]).unwrap();
        assert!(matches!(
            delete.command,
            Command::Flow {
                action: Flow::Delete { all: true, .. }
            }
        ));

        let baseline = Arguments::try_parse_from(["yi", "flow", "baseline"]).unwrap();
        assert!(matches!(
            baseline.command,
            Command::Flow {
                action: Flow::Baseline { .. }
            }
        ));

        assert!(
            Arguments::try_parse_from([
                "yi", "flow", "write", "--text", "A-->B", "--file", "a.mmd"
            ])
            .is_err()
        );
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
