use crate::cli::{Bot, Command, ProviderName, Schedule, ScheduleSaveArgs, Session, SessionMessage};
use crate::i18n::t;
use clap::{Args, Subcommand};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Action {
    /// List paired hosts explicitly enabled for agent delegation
    Hosts,
    /// Discover workspaces and providers on the target host
    Catalog(Target),
    /// List active sessions on the target host
    Sessions(Sessions),
    /// Dispatch a task to a new background agent on the target host
    New(Box<Create>),
    /// Send a follow-up to a session on the target host
    Send(SendMessage),
    /// List Bots on the target host
    Bots(Target),
    /// Run a preset Bot in a workspace on the target host
    Bot(RunBot),
    /// Read messages on the target host
    Read(Read),
    /// Check a receipt on the same host that issued it
    Wait(Wait),
    /// Schedule work on the target host, using its clock and time zone
    Schedule(Schedules),
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Target {
    #[arg(allow_hyphen_values = true)]
    host: String,
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sessions {
    #[arg(allow_hyphen_values = true)]
    host: String,
    #[arg(long)]
    workspace: Option<String>,
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Create {
    #[arg(allow_hyphen_values = true)]
    host: String,
    workspace: String,
    #[arg(long)]
    agent: ProviderName,
    #[arg(long)]
    text: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    model: Option<String>,
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendMessage {
    #[arg(allow_hyphen_values = true)]
    host: String,
    id: String,
    #[arg(long)]
    text: String,
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunBot {
    #[arg(allow_hyphen_values = true)]
    host: String,
    workspace: String,
    id: Uuid,
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Read {
    #[arg(allow_hyphen_values = true)]
    host: String,
    id: String,
    #[arg(long)]
    limit: Option<usize>,
    #[arg(long)]
    since: Option<String>,
    #[arg(long)]
    search: Option<String>,
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    #[arg(allow_hyphen_values = true)]
    host: String,
    id: String,
    message_id: Uuid,
    /// Maximum seconds to wait (default 20, 0 checks once)
    #[arg(long)]
    timeout: Option<u32>,
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Schedules {
    #[arg(allow_hyphen_values = true)]
    host: String,
    #[command(subcommand)]
    action: Task,
}

#[derive(Subcommand, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Task {
    /// List scheduled tasks
    List {
        #[arg(long)]
        #[serde(default)]
        enabled: bool,
    },
    /// Read scheduled task details and recent runs
    Show {
        id: Uuid,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Create a schedule that starts a fresh agent or Bot session on each run
    Save(Box<Save>),
    /// Enable a scheduled task
    Enable { id: Uuid },
    /// Pause a scheduled task
    Disable { id: Uuid },
    /// Request one immediate run
    Run { id: Uuid },
}

#[derive(Args, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Save {
    #[arg(long)]
    name: String,
    #[arg(long)]
    workspace: String,
    #[arg(long, conflicts_with = "bot", required_unless_present = "bot")]
    agent: Option<ProviderName>,
    #[arg(long, requires = "agent")]
    model: Option<String>,
    #[arg(long)]
    bot: Option<Uuid>,
    #[arg(long, required_unless_present = "bot")]
    text: Option<String>,
    /// One-shot trigger (YYYY-MM-DD HH:MM or RFC3339)
    #[arg(long)]
    once: Option<String>,
    /// Interval in minutes
    #[arg(long)]
    every: Option<u32>,
    /// Daily trigger (HH:MM)
    #[arg(long)]
    daily: Option<String>,
    /// Weekly trigger (days@HH:MM)
    #[arg(long)]
    weekly: Option<String>,
    /// Five-field cron expression
    #[arg(long)]
    cron: Option<String>,
    #[arg(long)]
    enabled: Option<bool>,
    #[arg(long)]
    catch_up: Option<bool>,
}

impl From<Task> for Schedule {
    fn from(task: Task) -> Self {
        match task {
            Task::List { enabled } => Self::List { enabled },
            Task::Show { id, limit } => Self::Show {
                id,
                limit: limit.unwrap_or(10),
            },
            Task::Save(p) => Self::Save(Box::new(ScheduleSaveArgs {
                delegated: false,
                id: None,
                name: Some(p.name),
                workspace: Some(p.workspace),
                agent: p.agent,
                model: p.model,
                bot: p.bot,
                session: None,
                group: None,
                reuse_session: Some(false),
                text: p.text,
                file: None,
                once: p.once,
                every: p.every,
                daily: p.daily,
                weekly: p.weekly,
                cron: p.cron,
                enabled: p.enabled,
                catch_up: p.catch_up,
            })),
            Task::Enable { id } => Self::Enable { id },
            Task::Disable { id } => Self::Disable { id },
            Task::Run { id } => Self::Run { id },
        }
    }
}

fn message(text: String) -> Box<SessionMessage> {
    Box::new(SessionMessage {
        text: Some(text),
        ..Default::default()
    })
}

pub(super) fn session(action: Session) -> Command {
    Command::Session { action }
}

impl Action {
    pub(super) fn request(self) -> Option<(String, Command)> {
        Some(match self {
            Self::Hosts => return None,
            Self::Catalog(p) => (p.host, Command::Catalog { refresh: false }),
            Self::Sessions(p) => (
                p.host,
                session(Session::List {
                    workspace: p.workspace,
                    archived: false,
                    side_chat: false,
                    parent: None,
                    since: None,
                }),
            ),
            Self::New(p) => (
                p.host,
                session(Session::New {
                    workspace: p.workspace,
                    agent: p.agent,
                    name: p
                        .name
                        .unwrap_or_else(|| t("New Session", "新会话").to_owned()),
                    model: p.model,
                    effort: None,
                    speed: None,
                    permission: None,
                    configs: Vec::new(),
                    wait: false,
                    message: message(p.text),
                    extensions: Default::default(),
                    activate: false,
                    standalone: false,
                    notify: false,
                    allow_delegation: false,
                    batch: None,
                }),
            ),
            Self::Send(p) => (
                p.host,
                session(Session::Send {
                    id: p.id,
                    message: message(p.text),
                    notify: false,
                    batch: None,
                }),
            ),
            Self::Bots(p) => (p.host, Command::Bot { action: Bot::List }),
            Self::Bot(p) => (
                p.host,
                Command::Bot {
                    action: Bot::Run {
                        workspace: p.workspace,
                        id: p.id,
                        activate: false,
                        notify: false,
                        batch: None,
                        allow_delegation: false,
                    },
                },
            ),
            Self::Read(p) => (
                p.host,
                session(Session::Read {
                    id: p.id,
                    limit: p.limit.unwrap_or(20),
                    since: p.since,
                    search: p.search,
                }),
            ),
            Self::Wait(p) => (
                p.host,
                session(Session::Wait {
                    id: p.id,
                    message: p.message_id,
                    timeout: p.timeout.unwrap_or(20),
                }),
            ),
            Self::Schedule(p) => (
                p.host,
                Command::Schedule {
                    action: p.action.into(),
                },
            ),
        })
    }
}
