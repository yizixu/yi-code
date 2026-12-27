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
#[command(name = "yi", version = crate::VERSION, about = "控制本机 yi-code 工作台和后台会话")]
pub struct Arguments {
    /// 指定应用数据目录，默认使用 YI_CODE_DATA_DIR、程序旁已有 data 目录或系统应用数据目录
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
    /// 启动独立会话引擎并持续处理本机请求
    Serve,
    /// 在标准输入输出上启动 yi-code MCP 服务
    Mcp,
    /// 列出、读取、安装、导出或移除工作台技能
    Skill {
        #[command(subcommand)]
        action: Skill,
    },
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
    #[command(about = "管理群聊、查看群消息或向群成员发送任务")]
    Group {
        #[command(subcommand)]
        action: Group,
    },
    /// 管理或运行全局 Bot
    Bot {
        #[command(subcommand)]
        action: Bot,
    },
    /// 管理或触发定时任务
    Schedule {
        #[command(subcommand)]
        action: Schedule,
    },
    /// 读取或维护全局、项目和 Bot 记忆
    Memory {
        #[command(subcommand)]
        action: Memory,
    },
    /// 操作工作区的终端
    Terminal {
        #[command(subcommand)]
        action: Terminal,
    },
    /// 管理或运行当前项目的快捷脚本
    Script {
        #[command(subcommand)]
        action: Script,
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

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Skill {
    #[command(about = "列出可用技能及适用场景")]
    List,
    #[command(about = "读取指定技能的 SKILL.md 正文")]
    Read { name: String },
    #[command(about = "安装本地 .md 文件或只含 SKILL.md 的目录")]
    Install { source: PathBuf },
    #[command(about = "将技能原文导出为新的 Markdown 文件")]
    Export { name: String, destination: PathBuf },
    #[command(about = "移除用户安装的技能")]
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
        .with_context(|| format!("无法将本地时间「{naive}」转换为带时区的时间戳"))
}

pub fn parse_since_cutoff(input: &str, now: DateTime<Local>) -> Result<DateTime<Local>> {
    let trimmed = input.trim();
    ensure!(
        !trimmed.is_empty(),
        "since 不能为空，可使用如 7d、24h、2026-12-14 或 RFC3339 时间"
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
    bail!(
        "无法解析 since 时间「{trimmed}」，支持相对时长（如 7d、24h、30m、1w）、日期（YYYY-MM-DD）、本地时间（YYYY-MM-DD HH:MM）或 RFC3339"
    )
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
    Add {
        path: PathBuf,
        /// 自定义项目名称（留空默认使用目录名）
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Workspace {
    /// 列出工作区
    List,
    /// 显示指定工作区
    Show { id: String },
    /// 选中宿主当前工作区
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

#[derive(clap::Args, Default, Serialize, Deserialize)]
pub struct SessionMessage {
    #[arg(long, conflicts_with = "file")]
    pub text: Option<String>,
    /// 从 UTF-8 文件读取消息正文
    #[arg(long)]
    #[serde(skip)]
    pub file: Option<PathBuf>,
    /// 附加图片或文件，可重复指定
    #[arg(long, value_name = "PATH")]
    #[serde(skip)]
    pub attach: Vec<PathBuf>,
    #[arg(skip)]
    pub attachments: yi_session::attachment::Attachments,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Session {
    /// 列出会话及其状态
    List {
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        archived: bool,
        #[arg(long, help = "只列出协作面板中的会话")]
        side_chat: bool,
        #[arg(
            long,
            value_name = "SESSION_ID",
            help = "只列出指定父会话的直接协助会话"
        )]
        parent: Option<String>,
        #[arg(
            long,
            value_name = "TIME",
            help = "只列出指定时间之后有活动的会话，并按活跃时间倒序排列（如 7d、24h、2026-12-14 或 RFC3339）"
        )]
        since: Option<String>,
    },
    /// 显示会话状态、模型选项、待审批操作和问题
    Show { id: String },
    /// 订阅运行中宿主的会话，立即输出完整快照，之后每次变化输出一行 JSON
    Watch { id: String },
    /// 读取会话消息（支持已加载会话、本地磁盘缓存或已归档协助记录）
    Read {
        id: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// 按正文子串搜索，忽略大小写
        #[arg(long)]
        search: Option<String>,
        #[arg(
            long,
            value_name = "TIME",
            help = "只返回指定时间之后的消息（如 7d、24h、2026-12-14 或 RFC3339）"
        )]
        since: Option<String>,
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
        #[command(flatten)]
        message: Box<SessionMessage>,
        #[arg(long)]
        activate: bool,
        #[arg(
            long,
            conflicts_with_all = ["notify", "batch", "allow_delegation"],
            help = "作为目标工作区的常规标签页会话创建（不进入协作面板、不回传、不自动归档）"
        )]
        standalone: bool,
        #[arg(long, help = "首条任务结束后自动唤醒调用会话")]
        notify: bool,
        #[arg(
            long,
            conflicts_with = "activate",
            help = "用户指定多层协作时，允许新协作会话继续创建会话"
        )]
        allow_delegation: bool,
        #[arg(
            long,
            help = "加入调用会话的同名批次，隐含 --notify，派发完用 batch-close 收批"
        )]
        batch: Option<String>,
    },
    /// 后台连接会话，加载已有历史
    Connect { id: String },
    /// 标记指定会话的未读回复为已读
    MarkRead { id: String },
    /// 在窗口中打开会话标签
    Open { id: String },
    /// 关闭会话标签
    Close { id: String },
    /// 归档一个或多个会话，逐项返回已归档 ID 和跳过原因
    Archive {
        #[arg(required = true, num_args = 1.., value_name = "ID")]
        ids: Vec<String>,
    },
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
        #[command(flatten)]
        message: Box<SessionMessage>,
        #[arg(long, help = "消息执行结束后自动唤醒调用会话")]
        notify: bool,
        #[arg(
            long,
            help = "加入调用会话的同名批次，隐含 --notify，派发完用 batch-close 收批"
        )]
        batch: Option<String>,
    },
    /// 结束指定批次的派发，全部任务结束后自动汇总一次
    BatchClose { batch: String },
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
    Steer {
        id: String,
        message: Uuid,
        /// 仅当指定轮次仍在进行时插话（取自 session watch 的 active_messages 首项）
        #[arg(long)]
        turn: Option<Uuid>,
    },
    /// 继续发送待发队列
    Resume { id: String },
    /// 中断正在执行的一轮
    Cancel {
        id: String,
        /// 仅当该消息仍在当前轮时取消
        #[arg(long)]
        message: Option<Uuid>,
    },
    /// 设置运行时提供的模型、思考程度、速度或权限选项
    Config {
        id: String,
        #[command(flatten)]
        options: ConfigOptions,
    },
    /// 确认当前审批选项（仅终端用户可用）
    Approve {
        id: String,
        request: Uuid,
        option: String,
        /// 已核对工具调用和选项
        #[arg(long)]
        confirm: bool,
    },
    /// 回答当前问题（仅终端用户可用）
    Answer {
        id: String,
        request: Uuid,
        /// UTF-8 JSON 对象，按字段 ID 填值，传 - 从标准输入读取
        #[arg(long, conflicts_with_all = ["decline", "cancel"])]
        #[serde(skip)]
        file: Option<PathBuf>,
        /// 跳过问题
        #[arg(long, conflicts_with = "cancel")]
        decline: bool,
        /// 取消本次提问
        #[arg(long)]
        cancel: bool,
        #[arg(skip)]
        values: Option<Value>,
    },
}

#[derive(clap::Args, Default, Serialize, Deserialize)]
pub struct ConfigOptions {
    #[arg(value_name = "KEY_OR_PAIR", help = "传入 KEY VALUE 或多个 KEY=VALUE")]
    args: Vec<String>,
    #[arg(long, help = "设置模型，支持精确值或唯一标签、子串匹配")]
    model: Option<String>,
    #[arg(long, help = "设置思考程度")]
    effort: Option<String>,
    #[arg(long, help = "设置速度模式")]
    speed: Option<String>,
    #[arg(long, help = "设置权限模式（仅终端用户可用）")]
    permission: Option<String>,
    #[arg(long = "config", value_name = "KEY=VALUE", value_parser = parse_config_pair, help = "设置任意选项，可重复传入")]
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
    #[command(about = "查看成员会话状态、配置及待审批操作")]
    Show { group_id: Uuid, member_slug: String },
    #[command(about = "在窗口中打开成员会话")]
    Open { group_id: Uuid, member_slug: String },
    #[command(about = "修改现有成员昵称")]
    Rename {
        group_id: Uuid,
        member_slug: String,
        #[arg(long)]
        name: String,
    },
    #[command(about = "连接并配置成员的模型、思考程度等选项")]
    Config {
        group_id: Uuid,
        member_slug: String,
        #[command(flatten)]
        options: ConfigOptions,
    },
    #[command(about = "在窗口中核对群成员审批，或由终端用户使用 --confirm 确认")]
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
    #[command(about = "列出群聊")]
    List {
        #[arg(long)]
        workspace: Option<String>,
    },
    #[command(about = "查看群聊及其成员")]
    Show { group_id: Uuid },
    #[command(about = "在窗口中打开指定群聊")]
    Open { group_id: Uuid },
    #[command(about = "关闭当前群聊，可指定群 ID 核对")]
    Close { group_id: Option<Uuid> },
    #[command(about = "管理群成员的昵称、会话、配置和审批")]
    Member {
        #[command(subcommand)]
        action: GroupMember,
    },
    #[command(about = "指定已有成员为主持人，或用 --clear 取消主持人")]
    Host {
        group_id: Uuid,
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        member_slug: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    #[command(about = "查询群聊的 @我 未读标记，可用 --clear 将指定群标记为已读")]
    Mentions {
        group_id: Option<Uuid>,
        #[arg(long, requires = "group_id")]
        clear: bool,
    },
    #[command(about = "读取群聊草稿，用 --text 保存或 --clear 清空")]
    Draft {
        group_id: Uuid,
        #[arg(long, conflicts_with = "clear")]
        text: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    #[command(about = "创建群聊和首位成员")]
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
    #[command(about = "添加群成员")]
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
    #[command(about = "移除群成员")]
    Remove { group_id: Uuid, member_slug: String },
    #[command(about = "重命名群聊")]
    Rename {
        group_id: Uuid,
        #[arg(long)]
        name: String,
    },
    #[command(about = "删除群聊")]
    Delete {
        group_id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
    #[command(about = "向群聊发送任务，正文开头支持连续 @昵称、@全体、@讨论，群成员可在本轮 @我")]
    Send {
        group_id: Uuid,
        #[arg(long)]
        text: String,
        #[arg(long, help = "指定 group show 返回的成员 slug")]
        to: Option<String>,
        #[arg(long, help = "向全员并行发送")]
        all: bool,
    },
    #[command(about = "等待指定轮次及其接力和汇总，遇到审批或提问时返回")]
    Wait {
        group_id: Uuid,
        round_id: Uuid,
        #[arg(long, default_value_t = 300, help = "最长等待秒数，0 表示只查询一次")]
        timeout: u32,
    },
    #[command(about = "读取群消息")]
    Read {
        group_id: Uuid,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    #[command(about = "查看群聊运行状态")]
    Status { group_id: Uuid },
    #[command(about = "停止全部或指定群成员")]
    Stop {
        group_id: Uuid,
        #[arg(long)]
        member: Option<String>,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Bot {
    /// 列出全局 Bot
    List,
    /// 查看 Bot 配置
    Show { id: Uuid },
    /// 新建全局 Bot，传入 ID 时更新。Bot 默认完全访问，仅限用户操作
    Save {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        name: String,
        #[arg(long)]
        agent: ProviderName,
        /// 默认模型 ID，空字符串表示跟随全局设置
        #[arg(long)]
        model: Option<String>,
        /// 默认思考程度，auto 表示跟随全局设置
        #[arg(long, value_parser = ["auto", "none", "minimal", "low", "medium", "high", "xhigh"])]
        effort: Option<String>,
        /// 使用快速模式
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        fast: Option<bool>,
        #[arg(long, help = "技能名，逗号分隔，all 表示全部，none 表示关闭")]
        skills: Option<String>,
        #[arg(
            long,
            help = "MCP 工具组 workspace,session,bot,group,memory，支持 all 或 none"
        )]
        tools: Option<String>,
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
        #[arg(long, help = "Bot 任务结束后自动唤醒调用会话")]
        notify: bool,
        #[arg(long, help = "加入协作批次，派发完用 batch-close 收批")]
        batch: Option<String>,
        #[arg(
            long,
            conflicts_with = "activate",
            help = "用户指定多层协作时，允许 Bot 继续创建会话"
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
    /// 一次性触发时间（YYYY-MM-DD HH:MM 或 RFC3339）
    #[arg(long, conflicts_with_all = ["every", "daily", "weekly", "cron"])]
    pub once: Option<String>,
    /// 固定间隔分钟数（1-10080）
    #[arg(long, conflicts_with_all = ["once", "daily", "weekly", "cron"])]
    pub every: Option<u32>,
    /// 每天触发时间（HH:MM，如 09:00）
    #[arg(long, conflicts_with_all = ["once", "every", "weekly", "cron"])]
    pub daily: Option<String>,
    /// 每周触发（格式：星期@HH:MM，如 1,3,5@09:30 或 周一,周五@18:00）
    #[arg(long, conflicts_with_all = ["once", "every", "daily", "cron"])]
    pub weekly: Option<String>,
    /// 标准 5 字段 Cron 表达式（分 时 日 月 周，如 "0 9 * * 1-5"）
    #[arg(long, conflicts_with_all = ["once", "every", "daily", "weekly"])]
    pub cron: Option<String>,
    /// 目标工作区 ID（智能体或 Bot 模式，默认 scratch）
    #[arg(long)]
    pub workspace: Option<String>,
    /// 使用指定智能体执行
    #[arg(long, conflicts_with_all = ["bot", "session", "group"])]
    pub agent: Option<ProviderName>,
    /// 指定模型（仅智能体模式）
    #[arg(long)]
    pub model: Option<String>,
    /// 使用指定全局 Bot 执行
    #[arg(long, conflicts_with_all = ["agent", "session", "group"])]
    pub bot: Option<Uuid>,
    /// 向指定已有会话发送消息
    #[arg(long, conflicts_with_all = ["agent", "bot", "group"])]
    pub session: Option<String>,
    /// 向指定群聊发送消息
    #[arg(long, conflicts_with_all = ["agent", "bot", "session"])]
    pub group: Option<Uuid>,
    /// 智能体/Bot 模式下复用固定会话
    #[arg(long)]
    pub reuse_session: Option<bool>,
    /// 任务提示词（Bot 模式留空则沿用 Bot 默认提示词）
    #[arg(long, conflicts_with = "file")]
    pub text: Option<String>,
    /// 从 UTF-8 文件读取任务提示词
    #[arg(long, conflicts_with = "text")]
    pub file: Option<PathBuf>,
    /// 是否启用（新建默认启用）
    #[arg(long)]
    pub enabled: Option<bool>,
    /// 错过计划时下次打开工作台补跑一次
    #[arg(long)]
    pub catch_up: Option<bool>,
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Schedule {
    /// 列出所有定时任务
    List {
        /// 仅列出已启用的任务
        #[arg(long)]
        enabled: bool,
    },
    /// 查看指定定时任务详情与最近执行记录
    Show {
        id: Uuid,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// 新建或修改定时任务（传入 --id 更新现有任务）
    Save(Box<ScheduleSaveArgs>),
    /// 启用定时任务
    Enable { id: Uuid },
    /// 暂停定时任务
    Disable { id: Uuid },
    /// 立即手动执行一次定时任务
    Run { id: Uuid },
    /// 删除定时任务
    Delete {
        id: Uuid,
        #[arg(long)]
        confirm: bool,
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
    /// 列出已打开的终端标签页
    List {
        #[arg(long)]
        workspace: Option<String>,
    },
    /// 启动或复用工作区终端
    Open { workspace: String },
    /// 读取终端当前屏幕
    Read {
        workspace: String,
        #[arg(long)]
        terminal: Option<Uuid>,
    },
    /// 输入文本，可用 --enter 执行一行命令
    Send {
        workspace: String,
        #[arg(long)]
        terminal: Option<Uuid>,
        #[arg(long)]
        text: String,
        #[arg(long)]
        enter: bool,
    },
    /// 关闭工作区终端（传入 --terminal 时仅关闭对应标签页）
    Close {
        workspace: String,
        #[arg(long)]
        terminal: Option<Uuid>,
    },
}

#[derive(Subcommand, Serialize, Deserialize)]
pub enum Script {
    /// 列出项目脚本（默认使用当前工作区所属项目）
    List {
        #[arg(long)]
        workspace: Option<String>,
    },
    /// 查看指定脚本详情（支持脚本 UUID 或名称）
    Show {
        script: String,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// 新增一条项目脚本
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
    /// 修改指定项目脚本（支持脚本 UUID 或名称）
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
    /// 删除指定项目脚本（支持脚本 UUID 或名称）
    Delete {
        script: String,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// 在工作区终端中运行指定项目脚本
    Run {
        script: String,
        #[arg(long)]
        workspace: Option<String>,
        /// 若工作区为当前活动工作区，打开并切换到终端面板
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
    /// 在界面中开始安装、更新、卸载、登录或注销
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
    SideChat,
    Browser,
}

pub const DATA_DIR: &str = "YI_CODE_DATA_DIR";
pub const SESSION_ID: &str = "YI_CODE_SESSION_ID";
pub const WORKSPACE_ID: &str = "YI_CODE_WORKSPACE_ID";
pub const CLI_PATH: &str = "YI_CODE_CLI";
const SKILLS: &str = "YI_CODE_SKILLS";
const TOOLS: &str = "YI_CODE_TOOLS";
const INSTRUCTIONS: &str = "本会话由 yi-code 托管。按用户授权使用已启用的工作台工具，审批交给用户。CLI 帮助见 `& $env:YI_CODE_CLI --help`。";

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
            .map_err(|_| anyhow::anyhow!("后台进程路径无法传给智能体"))?;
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
        parts.push(format!(
            "当前会话：workspace_id={}，session_id={}\n{INSTRUCTIONS}",
            self.workspace, self.session
        ));
        if self.skills.as_ref().is_none_or(|skills| !skills.is_empty()) {
            parts.push("操作工作台或代码审查时，用 yi_skill_list 发现适用技能，按需用 yi_skill_read 读取。用户指定智能体、模型、Bot 协助或要求异步、多线程时，读取 yi-orchestration，使用工作台协作。要第二意见、两方会诊或交接任务时，分别读取 yi-advisor、yi-committee、yi-handoff。原生子代理用于当前会话内部工作。".into());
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
        "无法定位 Windows LocalAppData 目录: {hr:#x}"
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
        .expect("缺少用户主目录")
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
                .with_context(|| format!("无效的 {key} 列表"))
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
            "安装、导出和移除技能由用户在普通终端中执行"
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
            ensure!(enabled(&name), "当前 Bot 未启用此技能");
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
                action: Session::Watch { .. }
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
            .context("应用已关闭")?;
        // A handoff can drop the host before it replies. Close the pipe so a
        // waiting client can reconnect. Only command errors go on the wire.
        result.await.context("命令没有返回结果")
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
    let dir = dir
        .canonicalize()
        .context("找不到应用数据目录，请先运行 yi serve 或启动工作台")?;
    let digest = Sha256::digest(dir.to_string_lossy().to_lowercase().as_bytes());
    Ok(ipc::endpoint(&format!("{digest:x}")))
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
pub fn watch(dir: &Path, id: String, on_event: impl FnMut(Value) -> Result<()>) -> Result<()> {
    watch_until(dir, id, on_event, std::future::pending())
}

/// 在调用线程订阅已运行宿主。收到停止信号或所有发送端释放时断开并成功返回。
pub fn watch_connected(
    dir: &Path,
    id: String,
    stop: async_channel::Receiver<()>,
    on_event: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    watch_until(dir, id, on_event, async {
        let _ = stop.recv().await;
    })
}

fn watch_until(
    dir: &Path,
    id: String,
    mut on_event: impl FnMut(Value) -> Result<()>,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let subscription = async {
        let pipe = pipe_name(dir)?;
        let request = Request::new(Command::Session {
            action: Session::Watch { id },
        });
        let (mut stream, mut reply) = timeout(DEADLINE, async {
            let mut stream = open_request(&pipe, &request, None).await?;
            let reply: Reply = read_packet(&mut stream).await?;
            Result::<_>::Ok((stream, reply))
        })
        .await
        .context(ErrorCode::Timeout.message("等待会话首份快照超时"))??;
        loop {
            on_event(reply.map_err(anyhow::Error::new)?)?;
            // 消费完才确认，慢客户端等待期间只保留最新的待发快照。
            stream.write_u8(1).await?;
            reply = read_packet(&mut stream)
                .await
                .context(ErrorCode::Disconnected.message("会话订阅已断开"))?;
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
                    ensure!(text.len() as u64 <= LIMIT, "回答超过 1 MiB");
                    text
                } else {
                    read_task_file(&path)?
                };
                *values = Some(
                    serde_json::from_str(text.trim_start_matches('\u{feff}'))
                        .context("回答必须是 JSON 对象")?,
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
            let mut status = latest.context("等待超时，尚未取得消息状态")?;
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
    result.context(ErrorCode::Timeout.message("命令结果等待超时，请先查询状态再决定是否重试"))?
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
                return Err(error)
                    .context(ErrorCode::Disconnected.message(
                        "无法连接 yi-code，请确认该数据目录的 yi serve 或工作台正在运行",
                    ));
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
    startup.recv().context("CLI 未能启动")?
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
