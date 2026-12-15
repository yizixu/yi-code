use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    sync::{Semaphore, oneshot},
    time::timeout,
};
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "yi", version, about = "控制本机正在运行的 yi-code 工作台")]
pub struct Arguments {
    /// 指定应用数据目录，默认使用 YI_CODE_DATA_DIR 或程序旁的 data 目录
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,
    /// 输出可供脚本读取的 JSON 回执
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Command {
    /// 查看窗口当前选中的项目、工作区和会话
    Status,
    /// 一次查看工作区、供应商及可用模型配置目录
    Catalog {
        /// 强制重新探测支持的供应商模型目录
        #[arg(long)]
        refresh: bool,
    },
    /// 刷新当前工作区及其 Git 状态
    Refresh,
    /// 查看注入的会话和工作区 ID
    Whoami,
    /// 查看或添加项目
    Project {
        #[command(subcommand)]
        action: Project,
    },
    /// 管理工作区和工作树绑定
    Workspace {
        #[command(subcommand)]
        action: Workspace,
    },
    /// 管理会话、读取消息或发送指令
    Session {
        #[command(subcommand)]
        action: Session,
    },
    /// 管理或运行全局 Bot
    Bot {
        #[command(subcommand)]
        action: Bot,
    },
    /// 读取或维护全局、项目和 Bot 记忆
    Memory {
        #[command(subcommand)]
        action: Memory,
    },
    /// 操作工作区的 PowerShell 终端
    Terminal {
        #[command(subcommand)]
        action: Terminal,
    },
    /// 查看或操作工作区的 Git 变更
    Git {
        #[command(subcommand)]
        action: Git,
    },
    /// 查看或打开工作区文件
    File {
        #[command(subcommand)]
        action: File,
    },
    /// 查看或修改应用设置
    Settings {
        #[command(subcommand)]
        action: Settings,
    },
    /// 查看或管理供应商
    Provider {
        #[command(subcommand)]
        action: Provider,
    },
    /// 操作当前工作区的右侧面板
    Panel {
        #[command(subcommand)]
        action: Panel,
    },
    /// 查看可用编辑器或用编辑器打开工作区
    Editor {
        #[command(subcommand)]
        action: Editor,
    },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderName {
    Codex,
    Antigravity,
    Opencode,
    Codebuddy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigPair {
    pub key: String,
    pub value: String,
}

pub fn parse_config_pair(input: &str) -> std::result::Result<ConfigPair, String> {
    let (key, value) = input
        .split_once('=')
        .ok_or_else(|| "配置项格式应为 KEY=VALUE".to_owned())?;
    let key = key.trim();
    let value = value.trim();
    if key.is_empty() || value.is_empty() {
        return Err("配置项的键和值均不能为空".to_owned());
    }
    Ok(ConfigPair {
        key: key.to_owned(),
        value: value.to_owned(),
    })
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
            "配置项的键和值均不能为空"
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
        "请至少提供一个配置项（如 KEY VALUE、KEY=VALUE 或 --model）"
    );
    pairs.sort_by_key(|pair| !pair.key.eq_ignore_ascii_case("model"));
    Ok(pairs)
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Project {
    /// 列出项目及其工作区
    List,
    /// 添加本地目录
    Add { path: PathBuf },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Workspace {
    /// 列出工作区
    List,
    /// 显示指定工作区
    Show { id: String },
    /// 在窗口中选中工作区
    Select { id: String },
    /// 在给定项目目录创建工作区
    Create {
        project: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long, conflicts_with = "worktree")]
        new_worktree: bool,
        #[arg(long)]
        worktree: Option<PathBuf>,
    },
    /// 改名或修改工作树绑定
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
    /// 删除工作区记录和会话
    Delete {
        id: String,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Session {
    /// 列出会话及其状态
    List {
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        archived: bool,
    },
    /// 显示会话状态、模型选项和待审批操作
    Show { id: String },
    /// 读取已加载到应用的会话消息
    Read {
        id: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// 新建独立会话，默认在后台启动
    New {
        workspace: String,
        #[arg(long)]
        agent: ProviderName,
        #[arg(long, default_value = "新会话")]
        name: String,
        /// 设置初始模型（支持精确值或唯一标签/子串匹配）
        #[arg(long)]
        model: Option<String>,
        /// 设置初始思考程度（如 low、medium、high）
        #[arg(long)]
        effort: Option<String>,
        /// 设置初始速度模式（如 default、priority）
        #[arg(long)]
        speed: Option<String>,
        /// 设置初始权限模式（仅终端用户可用）
        #[arg(long)]
        permission: Option<String>,
        /// 设置任意初始选项，格式 KEY=VALUE，可重复传入
        #[arg(long = "config", value_name = "KEY=VALUE", value_parser = parse_config_pair)]
        configs: Vec<ConfigPair>,
        /// 等待会话就绪并返回当前配置快照（传入任意配置项时自动启用）
        #[arg(long)]
        wait: bool,
        #[arg(long, conflicts_with = "file")]
        text: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        activate: bool,
    },
    /// 后台连接会话，加载已有历史
    Connect { id: String },
    /// 在窗口中打开会话标签
    Open { id: String },
    /// 关闭会话标签
    Close { id: String },
    /// 归档会话
    Archive { id: String },
    /// 从归档中恢复会话
    Restore { id: String },
    /// 删除本地会话记录
    Delete {
        id: String,
        #[arg(long)]
        confirm: bool,
    },
    /// 向指定会话发送消息，忙碌时排队
    Send {
        id: String,
        #[arg(long, required_unless_present = "file", conflicts_with = "file")]
        text: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// 按消息 ID 等待指定回复，遇到审批或追问时返回当前状态
    Wait {
        id: String,
        message: Uuid,
        /// 最长等待秒数，0 表示只查询一次
        #[arg(long, default_value_t = 300)]
        timeout: u32,
    },
    /// 查看会话的待发队列
    Queue { id: String },
    /// 从队列中移除指定消息
    Dequeue { id: String, message: Uuid },
    /// 将指定消息移到队首
    MoveToFront { id: String, message: Uuid },
    /// 将指定队列消息插入当前回复轮次
    Steer { id: String, message: Uuid },
    /// 继续发送待发队列
    Resume { id: String },
    /// 中断正在执行的一轮
    Cancel { id: String },
    /// 设置运行时提供的模型、思考程度、速度或权限选项
    Config {
        id: String,
        /// 兼容 KEY VALUE 写法，或传多个 KEY=VALUE
        #[arg(value_name = "KEY_OR_PAIR")]
        args: Vec<String>,
        /// 设置模型（支持精确值或唯一标签/子串匹配）
        #[arg(long)]
        model: Option<String>,
        /// 设置思考程度
        #[arg(long)]
        effort: Option<String>,
        /// 设置速度模式
        #[arg(long)]
        speed: Option<String>,
        /// 设置权限模式（仅终端用户可用）
        #[arg(long)]
        permission: Option<String>,
        /// 设置任意选项，格式 KEY=VALUE，可重复传入
        #[arg(long = "config", value_name = "KEY=VALUE", value_parser = parse_config_pair)]
        configs: Vec<ConfigPair>,
    },
    /// 在窗口中确认待审批操作
    Approve {
        id: String,
        request: Uuid,
        option: String,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Bot {
    /// 列出全局 Bot
    List,
    /// 查看 Bot 配置
    Show { id: Uuid },
    /// 新建全局 Bot，传入 ID 时更新
    Save {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        name: String,
        #[arg(long)]
        agent: ProviderName,
        #[arg(long, required_unless_present = "file", conflicts_with = "file")]
        text: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// 删除 Bot 配置并保留已有会话
    Delete {
        id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
    /// 在指定工作区使用 Bot 创建新会话并发送任务
    Run {
        workspace: String,
        id: Uuid,
        #[arg(long)]
        activate: bool,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Memory {
    /// 列出全局、项目和 Bot 记忆目标
    Targets,
    /// 查看记忆列表（target 支持 global、project、project:KEY、self 或 Bot UUID）
    List {
        #[arg(long, default_value = "global")]
        target: String,
    },
    /// 新增一条记忆（target 支持 global、project、project:KEY、self 或 Bot UUID）
    Add {
        #[arg(long)]
        target: String,
        #[arg(long)]
        text: String,
    },
    /// 修改指定序号（从 1 开始）的记忆内容
    Update {
        #[arg(long)]
        target: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        text: String,
    },
    /// 删除指定序号（从 1 开始）的记忆
    Delete {
        #[arg(long)]
        target: String,
        #[arg(long)]
        index: usize,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Terminal {
    /// 启动或复用工作区终端
    Open { workspace: String },
    /// 读取终端当前屏幕
    Read { workspace: String },
    /// 输入文本，可用 --enter 执行一行命令
    Send {
        workspace: String,
        #[arg(long)]
        text: String,
        #[arg(long)]
        enter: bool,
    },
    /// 关闭工作区终端
    Close { workspace: String },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum GitArea {
    Staged,
    Working,
    Untracked,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Git {
    /// 查看分支和文件变更
    Status { workspace: String },
    /// 查看单文件差异
    Diff {
        workspace: String,
        path: String,
        #[arg(long)]
        area: GitArea,
    },
    /// 暂存一个工作区文件
    Stage { workspace: String, path: String },
    /// 取消暂存一个文件
    Unstage { workspace: String, path: String },
    /// 核对暂存区，返回提交时使用的确认值
    Review { workspace: String },
    /// 提交已经核对的暂存内容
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
    /// 列出工作区内一个目录的文件
    List {
        workspace: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 读取工作区内一个文件的预览
    Read { workspace: String, path: PathBuf },
    /// 在当前工作区的右侧面板预览文件
    Preview {
        workspace: String,
        path: PathBuf,
        #[arg(long)]
        line: Option<u32>,
    },
    /// 将文件路径复制到剪贴板
    CopyPath { workspace: String, path: PathBuf },
    /// 将文件内容复制到剪贴板
    CopyContent { workspace: String, path: PathBuf },
    /// 用系统默认应用打开文件
    Open { workspace: String, path: PathBuf },
    /// 在资源管理器中显示文件
    Reveal { workspace: String, path: PathBuf },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Settings {
    /// 查看外观、通用及侧栏设置
    Get,
    /// 以 JSON 参数保存设置项
    Set { key: String, value: String },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Provider {
    /// 查看供应商状态
    List,
    /// 查看供应商可用的模型与配置项
    Models {
        #[arg(long)]
        agent: Option<ProviderName>,
        /// 强制重新探测支持的供应商模型目录
        #[arg(long)]
        refresh: bool,
    },
    /// 开始重新检测供应商状态
    Refresh,
    /// 启用供应商
    Enable { agent: ProviderName },
    /// 停用供应商
    Disable { agent: ProviderName },
    /// 在界面中开始安装、卸载、登录或注销
    Manage {
        agent: ProviderName,
        operation: ProviderOperation,
    },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum ProviderOperation {
    Install,
    Uninstall,
    Login,
    Logout,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Panel {
    /// 展开或切换面板
    Open { panel: PanelName },
    /// 关闭一个面板标签
    Close { panel: PanelName },
    /// 设置左侧或右侧栏的展开状态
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
    /// 列出已检测到的编辑器
    List,
    /// 用已检测到的编辑器打开工作区
    Open { workspace: String, name: String },
}

#[derive(Clone, Copy, ValueEnum, Serialize, Deserialize)]
pub enum PanelName {
    Files,
    Review,
    Terminal,
}

pub const DATA_DIR: &str = "YI_CODE_DATA_DIR";
pub const SESSION_ID: &str = "YI_CODE_SESSION_ID";
pub const WORKSPACE_ID: &str = "YI_CODE_WORKSPACE_ID";
pub const CLI_PATH: &str = "YI_CODE_CLI";
pub const INSTRUCTIONS: &str = r#"本会话由 yi-code 托管。若当前任务涉及操作工作台或跨会话协作，在 PowerShell 中用 `& $env:YI_CODE_CLI ... --json` 调用（用固定 ID 指定目标，优先一条命令完成，`--json` 统一返回 `{"ok":true,"result":...}`）。
- 查工作区、供应商和可用模型可用 `catalog`、`provider models [--agent codex|antigravity|opencode|codebuddy]`、`status`、`whoami`。
- 一步建会话并配置或发消息可用 `session new <WORKSPACE_ID> --agent <codex|antigravity|opencode|codebuddy> [--model <V>] [--effort <V>] [--speed <V>] [--config KEY=VALUE] [--text <TEXT>] [--activate]`。
- 修改配置、发消息和读历史可用 `session config <ID> [KEY=VALUE ...] [--model <V>] [--effort <V>]`、`session send <ID> --text <TEXT>`、`session read <ID>`、`session show <ID>`（`<ID>` 同时支持 `chat-/bot-` ID 与 `provider_session_id`）。
- 用发送回执中的 `message_id` 执行 `session wait <ID> <MESSAGE_ID> [--timeout <秒数>]` 等待指定消息的回复。结果在 `replies` 中，先检查 `state`，`--timeout 0` 只查状态。等待超时可使用同一个 ID 继续等待。
- 除 `--help`/`whoami` 外，其余命令通过本机命名管道连接 `yi-code`，在受限沙箱中会报 `os error 5`。执行时请关闭 Profile（`-NoProfile` / `login: false`）并直接申请沙箱外权限（如 Codex 使用 `sandbox_permissions: require_escalated`）。
- 其他命令见 `--help`、`workspace --help`、`bot --help`。按用户授权操作，涉及审批交由用户确认。"#;

pub struct HostContext {
    executable: PathBuf,
    data_dir: PathBuf,
    workspace: String,
    session: String,
    persona_section: Option<String>,
}

impl HostContext {
    pub fn new(data_dir: &Path, workspace: &str, session: &str) -> Option<Self> {
        let executable = std::env::current_exe().ok()?.with_file_name("yi.exe");
        executable.is_file().then(|| Self {
            executable,
            data_dir: data_dir.to_owned(),
            workspace: workspace.to_owned(),
            session: session.to_owned(),
            persona_section: None,
        })
    }

    pub fn with_persona_section(mut self, section: impl Into<String>) -> Self {
        let section = section.into();
        if !section.trim().is_empty() {
            self.persona_section = Some(section);
        }
        self
    }

    pub fn configure(&self, command: &mut std::process::Command) {
        command
            .env(CLI_PATH, &self.executable)
            .env(DATA_DIR, &self.data_dir)
            .env(WORKSPACE_ID, &self.workspace)
            .env(SESSION_ID, &self.session);
    }

    pub fn instructions(&self, memory: Option<&str>) -> String {
        let mut parts = Vec::new();
        if let Some(persona) = &self.persona_section
            && !persona.trim().is_empty()
        {
            parts.push(persona.trim().to_owned());
        }
        parts.push(format!(
            "当前会话：workspace_id={}，session_id={}\n{INSTRUCTIONS}",
            self.workspace, self.session
        ));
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

pub fn prompt_prefix() -> String {
    format!("[yi-code CLI]\n{INSTRUCTIONS}\n[/yi-code CLI]\n\n")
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

pub fn default_data_dir() -> PathBuf {
    std::env::var_os(DATA_DIR)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .expect("可执行文件路径")
                .with_file_name("data")
        })
}

pub fn identity() -> Value {
    json!({"session_id": std::env::var(SESSION_ID).ok(), "workspace_id": std::env::var(WORKSPACE_ID).ok()})
}

pub struct Invocation {
    pub command: Command,
    pub sender: Option<String>,
    pub reply: oneshot::Sender<Result<Value>>,
}

#[derive(Serialize, Deserialize)]
struct Request {
    command: Command,
    sender: Option<String>,
}

const MAX_PACKET: usize = 16 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(65);

fn pipe_name(dir: &Path) -> Result<String> {
    let dir = dir
        .canonicalize()
        .context("找不到应用数据目录，请先启动 yi-code")?;
    let digest = Sha256::digest(dir.to_string_lossy().to_lowercase().as_bytes());
    Ok(format!(r"\\.\pipe\yi-code-{digest:x}"))
}

fn read_task_file(path: &Path) -> Result<String> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let metadata = path
        .metadata()
        .with_context(|| format!("无法访问任务文件：{}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "任务文件必须是普通文件：{}",
        path.display()
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .with_context(|| format!("无法读取任务文件：{}", path.display()))?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "任务文件超过 1 MiB");
    let mut text = String::from_utf8(bytes)
        .with_context(|| format!("无法读取 UTF-8 任务文件：{}", path.display()))?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    Ok(text)
}

pub fn call(dir: Option<&Path>, mut command: Command) -> Result<Value> {
    let default = default_data_dir();
    let pipe = pipe_name(dir.unwrap_or(&default))?;
    match &mut command {
        Command::Session {
            action: Session::New { text, file, .. } | Session::Send { text, file, .. },
        }
        | Command::Bot {
            action: Bot::Save { text, file, .. },
        } => {
            if let Some(path) = file.take() {
                *text = Some(read_task_file(&path)?);
            }
        }
        Command::Project {
            action: Project::Add { path },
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
        } => Duration::from_secs(u64::from(*timeout)),
        _ => Duration::ZERO,
    };
    let request = Request {
        command,
        sender: std::env::var(SESSION_ID).ok(),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            if wait.is_zero() {
                call_pipe(&pipe, &request).await
            } else {
                wait_for_reply(&pipe, &request, wait).await
            }
        })
}

async fn wait_for_reply(pipe: &str, request: &Request, wait: Duration) -> Result<Value> {
    let mut latest = None;
    let followed = timeout(wait, async {
        loop {
            let status = call_pipe(pipe, request).await?;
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
            let mut status = latest.context("等待超时，尚未取得消息状态")?;
            status["timed_out"] = json!(true);
            Ok(status)
        }
    }
}

async fn call_pipe(pipe: &str, request: &Request) -> Result<Value> {
    timeout(DEADLINE, async {
        let mut stream = loop {
            match ClientOptions::new().open(pipe) {
                Ok(stream) => break stream,
                Err(error) if error.raw_os_error() == Some(231) => {
                    tokio::time::sleep(Duration::from_millis(50)).await
                }
                Err(error) => {
                    return Err(error).context("无法连接 yi-code，请确认该数据目录的窗口正在运行");
                }
            }
        };
        write_packet(&mut stream, request).await?;
        let reply: std::result::Result<Value, String> = read_packet(&mut stream).await?;
        stream.write_u8(1).await?;
        reply.map_err(anyhow::Error::msg)
    })
    .await
    .context("命令结果等待超时，请先查询状态再决定是否重试")?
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
    startup.recv().context("CLI 未能启动")?
}

async fn listen(
    pipe: &str,
    inbox: async_channel::Sender<Invocation>,
    ready: std::sync::mpsc::SyncSender<Result<()>>,
) {
    let mut server = match make_pipe(pipe, true) {
        Ok(server) => server,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    let slots = std::sync::Arc::new(Semaphore::new(16));
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else {
            return;
        };
        if server.connect().await.is_err() {
            return;
        }
        let Ok(next) = make_pipe(pipe, false) else {
            return;
        };
        let stream = std::mem::replace(&mut server, next);
        let inbox = inbox.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = timeout(DEADLINE + Duration::from_secs(2), handle(stream, inbox)).await;
        });
    }
}

fn make_pipe(pipe: &str, first: bool) -> Result<NamedPipeServer> {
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
        return Err(std::io::Error::last_os_error()).context("无法创建 CLI 管道访问规则");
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
    result.context("无法创建 yi-code CLI 管道")
}

async fn handle(
    mut stream: NamedPipeServer,
    inbox: async_channel::Sender<Invocation>,
) -> Result<()> {
    let request: Request = read_packet(&mut stream).await?;
    let (reply, result) = oneshot::channel();
    inbox
        .send(Invocation {
            command: request.command,
            sender: request.sender,
            reply,
        })
        .await
        .context("应用已关闭")?;
    let result = result
        .await
        .context("命令没有返回结果")?
        .map_err(|error| format!("{error:#}"));
    write_packet(&mut stream, &result).await?;
    stream.read_u8().await?;
    Ok(())
}

async fn write_packet(
    stream: &mut (impl AsyncWriteExt + Unpin),
    value: &impl Serialize,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_PACKET, "数据超过 CLI 大小上限");
    stream.write_u32_le(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    Ok(())
}

async fn read_packet<T: DeserializeOwned>(stream: &mut (impl AsyncReadExt + Unpin)) -> Result<T> {
    let len = stream.read_u32_le().await? as usize;
    ensure!(len <= MAX_PACKET, "数据超过 CLI 大小上限");
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            "任务文件超过 1 MiB"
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
                    text,
                    ..
                },
        } = parsed.command
        else {
            panic!("expected session new");
        };
        assert_eq!(workspace, "ws-1");
        assert_eq!(text.as_deref(), Some("hello"));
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
            action:
                Session::Config {
                    args,
                    model,
                    effort,
                    speed,
                    permission,
                    configs,
                    ..
                },
        } = legacy.command
        else {
            panic!("expected session config");
        };
        assert_eq!(
            resolve_config_args(args, model, effort, speed, permission, configs).unwrap(),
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
            action:
                Session::Config {
                    args,
                    model,
                    effort,
                    speed,
                    permission,
                    configs,
                    ..
                },
        } = multi.command
        else {
            panic!("expected session config");
        };
        assert_eq!(
            resolve_config_args(args, model, effort, speed, permission, configs).unwrap(),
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
        }
        .with_persona_section("[Bot 角色设定]\n当前身份：秘书\n回答简洁直接。");
        let prefixed = format!("{}你好世界", host.prompt_prefix("当前项目记忆"));
        assert!(prefixed.contains("当前项目记忆"));
        assert!(prefixed.contains("[Bot 角色设定]"));
        assert!(prefixed.contains("workspace_id=ws-42"));
        assert!(prefixed.contains("session_id=chat-99"));
        assert!(prefixed.contains("YI_CODE_CLI"));
        assert_eq!(user_text(&prefixed), "你好世界");
        assert_eq!(user_text(&prefixed), "你好世界");
        assert_eq!(user_text("普通消息"), "普通消息");
    }
}
