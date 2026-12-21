use crate::{
    agent::Agent,
    git::{self, Area},
    store::{Bot, Conversation},
};
use agent_client_protocol::v1::schema::AvailableCommand;
use gpui::assets::IconName;
use std::{
    collections::VecDeque,
    ops::Range,
    path::{Path, PathBuf},
};

const MAX_WORKSPACE_FILES: usize = 2_000;
const MAX_POPUP_ITEMS: usize = 12;
const MAX_SLASH_POPUP_ITEMS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TriggerKind {
    Mention,
    Context,
    Slash,
}

impl TriggerKind {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Mention => "@ 搜索工作台",
            Self::Context => "# 引用上下文（变更 / 会话 / Bot）",
            Self::Slash => "/ 命令与技能",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Trigger {
    pub(super) kind: TriggerKind,
    pub(super) range: Range<usize>,
    pub(super) query: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkspaceEntry {
    pub(super) path: String,
    pub(super) name: String,
    pub(super) is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LocalCommand {
    NewSession,
    ClearInput,
    OpenFiles,
    OpenTerminal,
    OpenReview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PopupAction {
    Insert(String),
    Reference(String),
    GroupMention(String),
    Local(LocalCommand),
}

#[derive(Clone)]
pub(super) struct PopupItem {
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) badge: Option<&'static str>,
    pub(super) icon: IconName,
    pub(super) action: PopupAction,
}

#[derive(Default)]
pub(super) struct PopupState {
    pub(super) trigger: Option<Trigger>,
    pub(super) selected: usize,
    pub(super) dismissed: Option<(String, usize)>,
    pub(super) references: Option<super::references::Catalog>,
}

impl PopupState {
    pub(super) fn is_open(&self) -> bool {
        self.trigger.is_some()
    }

    pub(super) fn close(&mut self) {
        self.trigger = None;
        self.selected = 0;
        self.references = None;
    }

    pub(super) fn dismiss(&mut self, text: &str, cursor: usize) {
        self.close();
        self.dismissed = Some((text.to_owned(), cursor));
    }

    pub(super) fn sync(&mut self, text: &str, cursor: usize) {
        if let Some((dismissed_text, dismissed_cursor)) = &self.dismissed {
            if dismissed_text == text && *dismissed_cursor == cursor {
                self.trigger = None;
                return;
            }
            self.dismissed = None;
        }
        let next = detect_trigger(text, cursor);
        if self.trigger != next {
            if next.as_ref().is_none_or(|t| t.kind != TriggerKind::Mention) {
                self.close();
            }
            self.selected = 0;
            self.trigger = next;
        }
    }
}

pub(super) fn detect_trigger(text: &str, cursor: usize) -> Option<Trigger> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let token_start = before.rfind(char::is_whitespace).map_or(0, |idx| {
        idx + before[idx..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &before[token_start..];
    let mut chars = token.chars();
    let first = chars.next()?;
    let query = chars.as_str();
    match first {
        '@' if !query.contains('「') => Some(Trigger {
            kind: TriggerKind::Mention,
            range: token_start..cursor,
            query: query.to_owned(),
        }),
        '#' => Some(Trigger {
            kind: TriggerKind::Context,
            range: token_start..cursor,
            query: query.to_owned(),
        }),
        '/' => Some(Trigger {
            kind: TriggerKind::Slash,
            range: token_start..cursor,
            query: query.to_owned(),
        }),
        _ => None,
    }
}

pub(super) fn scan_workspace_files(root: &Path) -> Vec<WorkspaceEntry> {
    const IGNORED: &[&str] = &[
        ".git",
        "target",
        "node_modules",
        ".cargo",
        ".local",
        "__pycache__",
        ".ruff_cache",
        ".venv",
        "venv",
        ".idea",
        ".vs",
        "dist",
    ];
    let mut results = Vec::new();
    let mut queue = VecDeque::from([PathBuf::new()]);
    while let Some(rel) = queue.pop_front() {
        let abs = if rel.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel)
        };
        let Ok(read_dir) = std::fs::read_dir(&abs) else {
            continue;
        };
        let mut entries: Vec<_> = read_dir.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let is_dir = file_type.is_dir();
            if is_dir && IGNORED.iter().any(|skip| name.eq_ignore_ascii_case(skip)) {
                continue;
            }
            let child_rel = if rel.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                rel.join(&name)
            };
            let display = child_rel.to_string_lossy().replace('\\', "/");
            results.push(WorkspaceEntry {
                path: display,
                name,
                is_dir,
            });
            if results.len() >= MAX_WORKSPACE_FILES {
                return results;
            }
            if is_dir {
                queue.push_back(child_rel);
            }
        }
    }
    results
}

fn format_mention_path(path: &str, is_dir: bool) -> String {
    let display = if is_dir && !path.ends_with('/') {
        format!("{path}/")
    } else {
        path.to_owned()
    };
    if display.contains(' ') {
        format!("@\"{display}\" ")
    } else {
        format!("@{display} ")
    }
}

pub(super) fn match_score(query: &str, primary: &str, secondary: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(100);
    }
    let q = query.to_lowercase();
    let p = primary.to_lowercase();
    let s = secondary.to_lowercase();
    if p == q {
        return Some(0);
    }
    if p.starts_with(&q) {
        return Some(10);
    }
    if p.contains(&q) {
        return Some(20);
    }
    if s.starts_with(&q) {
        return Some(30);
    }
    if s.contains(&q) {
        return Some(40);
    }
    let mut chars = q.chars().peekable();
    for ch in s.chars() {
        if chars.peek() == Some(&ch) {
            chars.next();
        }
    }
    chars.peek().is_none().then_some(60)
}

pub(super) fn build_context_items(
    query: &str,
    is_git: bool,
    branch: &str,
    git_files: &[git::Change],
    workspace_files: &[WorkspaceEntry],
    sibling_sessions: &[&Conversation],
    bots: &[Bot],
) -> Vec<PopupItem> {
    let mut scored: Vec<(u32, PopupItem)> = Vec::new();
    if is_git
        && !git_files.is_empty()
        && let Some(score) = match_score(query, "changes", "git changes diff 变更")
    {
        let summary = git_files
            .iter()
            .take(10)
            .map(|f| format!("@{}", f.path))
            .collect::<Vec<_>>()
            .join(" ");
        scored.push((
            score,
            PopupItem {
                label: "#changes".into(),
                detail: format!("引用当前 {} 个未提交变更文件", git_files.len()),
                badge: Some("Git"),
                icon: IconName::GitCompareArrows,
                action: PopupAction::Insert(format!("当前变更文件：{summary} ")),
            },
        ));
    }
    if is_git
        && !branch.is_empty()
        && let Some(score) = match_score(query, "branch", &format!("branch {branch} 分支"))
    {
        scored.push((
            score + 2,
            PopupItem {
                label: format!("#branch ({branch})"),
                detail: "引用当前 Git 分支名".into(),
                badge: Some("Git"),
                icon: IconName::GitBranch,
                action: PopupAction::Insert(format!("当前分支 `{branch}` ")),
            },
        ));
    }
    for file in git_files {
        let Some(score) = match_score(query, &file.path, &format!("{} {}", file.status, file.path))
        else {
            continue;
        };
        let area = match file.area {
            Area::Staged => "已暂存",
            Area::Working => "未暂存",
            Area::Untracked => "未跟踪",
        };
        scored.push((
            score + 5,
            PopupItem {
                label: file.path.clone(),
                detail: format!("{area} · {}", file.status),
                badge: Some("变更"),
                icon: IconName::FileDiff,
                action: PopupAction::Insert(format_mention_path(&file.path, false)),
            },
        ));
    }
    for session in sibling_sessions {
        let search = format!(
            "session {} {} {}",
            session.name,
            session.slug,
            session.agent.name()
        );
        let Some(score) = match_score(query, &session.name, &search) else {
            continue;
        };
        scored.push((
            score + 15,
            PopupItem {
                label: session.name.clone(),
                detail: format!("{} · {}", session.agent.name(), session.slug),
                badge: Some("会话"),
                icon: IconName::MessageSquare,
                action: PopupAction::Insert(format!("{} ", session.slug)),
            },
        ));
    }
    for bot in bots {
        let search = format!("bot {} {}", bot.name, bot.prompt);
        let Some(score) = match_score(query, &bot.name, &search) else {
            continue;
        };
        scored.push((
            score + 20,
            PopupItem {
                label: bot.name.clone(),
                detail: bot
                    .prompt
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(48)
                    .collect(),
                badge: Some("Bot"),
                icon: IconName::Bot,
                action: PopupAction::Insert(format!("{} ", bot.prompt)),
            },
        ));
    }
    if !query.is_empty() {
        for entry in workspace_files.iter().filter(|e| !e.is_dir) {
            let Some(score) = match_score(query, &entry.name, &entry.path) else {
                continue;
            };
            scored.push((
                score + 30,
                PopupItem {
                    label: entry.name.clone(),
                    detail: entry.path.clone(),
                    badge: Some("文件"),
                    icon: IconName::File,
                    action: PopupAction::Insert(format_mention_path(&entry.path, false)),
                },
            ));
        }
    }
    scored.sort_by_key(|(score, _)| *score);
    scored.truncate(MAX_POPUP_ITEMS);
    scored.into_iter().map(|(_, item)| item).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodexSlashKind {
    Command,
    Prompt,
    Skill,
}

fn codex_slash_kind(cmd: &AvailableCommand) -> CodexSlashKind {
    match cmd
        .meta
        .as_ref()
        .and_then(|meta| meta.get("kind"))
        .and_then(|value| value.as_str())
    {
        Some("command") => CodexSlashKind::Command,
        Some("prompt") => CodexSlashKind::Prompt,
        _ => CodexSlashKind::Skill,
    }
}

fn codex_command_icon(name: &str) -> IconName {
    match name {
        "compact" => IconName::Minimize2,
        "review" => IconName::GitCompareArrows,
        "goal" => IconName::ClipboardList,
        "shell" => IconName::Terminal,
        "status" => IconName::BookOpen,
        "mcp" => IconName::Wrench,
        _ => IconName::Terminal,
    }
}

pub(super) fn build_slash_items(
    query: &str,
    agent: Agent,
    is_git: bool,
    available_commands: &[AvailableCommand],
) -> Vec<PopupItem> {
    let mut scored: Vec<(u32, PopupItem)> = Vec::new();
    let is_codex = agent == Agent::CodexChat;
    let empty_query = query.trim().is_empty();

    // 1. Runtime-reported slash commands / custom prompts / Codex skills
    for cmd in available_commands {
        let search = format!("{} {}", cmd.name, cmd.description);
        let Some(score) = match_score(query, &cmd.name, &search) else {
            continue;
        };
        if is_codex {
            let kind = codex_slash_kind(cmd);
            let (label, insert, badge, icon, tier_offset) = match kind {
                CodexSlashKind::Command => {
                    let insert = match cmd.name.as_str() {
                        "compact" | "status" | "mcp" => format!("/{}", cmd.name),
                        _ => format!("/{} ", cmd.name),
                    };
                    (
                        format!("/{}", cmd.name),
                        insert,
                        "Codex",
                        codex_command_icon(&cmd.name),
                        0,
                    )
                }
                CodexSlashKind::Prompt => (
                    format!("/{}", cmd.name),
                    format!("/{} ", cmd.name),
                    "Prompt",
                    IconName::File,
                    if empty_query { 10 } else { 1 },
                ),
                CodexSlashKind::Skill => (
                    format!("${}", cmd.name),
                    format!("${} ", cmd.name),
                    "Skill",
                    IconName::Sparkles,
                    if empty_query { 15 } else { 2 },
                ),
            };
            scored.push((
                score + tier_offset,
                PopupItem {
                    label,
                    detail: cmd.description.clone(),
                    badge: Some(badge),
                    icon,
                    action: PopupAction::Insert(insert),
                },
            ));
        } else {
            scored.push((
                score,
                PopupItem {
                    label: format!("/{}", cmd.name),
                    detail: cmd.description.clone(),
                    badge: Some(if agent == Agent::PiChat { "Pi" } else { "ACP" }),
                    icon: IconName::Sparkles,
                    action: PopupAction::Insert(format!("/{} ", cmd.name)),
                },
            ));
        }
    }

    // 2. Built-in workbench & common agent slash commands
    let builtins: &[(&str, &str, &str, IconName, PopupAction)] = &[
        (
            "plan",
            "先分析需求并制定详细方案，确认后再动手",
            "提示",
            IconName::ClipboardList,
            PopupAction::Insert("请先分析需求并给出实现计划，待我确认后再修改代码。".into()),
        ),
        (
            "review",
            "审查当前工作区的代码改动并指出潜在问题",
            "提示",
            IconName::GitCompareArrows,
            PopupAction::Insert(
                "请审查当前工作区的代码变更，指出潜在 Bug、边界问题和改进建议。".into(),
            ),
        ),
        (
            "explain",
            "解释代码结构、数据流和关键实现细节",
            "提示",
            IconName::BookOpen,
            PopupAction::Insert("请解释以下代码的逻辑与关键实现：".into()),
        ),
        (
            "fix",
            "定位根因并修复报错或异常行为",
            "提示",
            IconName::Wrench,
            PopupAction::Insert("请排查根因并修复以下问题：".into()),
        ),
        (
            "test",
            "运行测试并补充必要的单元测试用例",
            "提示",
            IconName::Check,
            PopupAction::Insert("请运行相关测试，补充必要的单元测试，并确认全部通过。".into()),
        ),
        (
            "compact",
            "压缩或总结当前对话上下文",
            "命令",
            IconName::Minimize2,
            PopupAction::Insert("/compact ".into()),
        ),
        (
            "new",
            "在当前工作区新建一个会话",
            "工作台",
            IconName::Plus,
            PopupAction::Local(LocalCommand::NewSession),
        ),
        (
            "clear",
            "清空当前输入框内容和附件",
            "工作台",
            IconName::Trash,
            PopupAction::Local(LocalCommand::ClearInput),
        ),
        (
            "files",
            "打开右侧文件浏览面板",
            "工作台",
            IconName::Folder,
            PopupAction::Local(LocalCommand::OpenFiles),
        ),
        (
            "terminal",
            "打开右侧终端面板",
            "工作台",
            IconName::Terminal,
            PopupAction::Local(LocalCommand::OpenTerminal),
        ),
    ];

    for (name, desc, badge, icon, action) in builtins {
        if scored
            .iter()
            .any(|(_, item)| item.label == format!("/{name}"))
        {
            continue;
        }
        let search = format!("{name} {desc}");
        let Some(score) = match_score(query, name, &search) else {
            continue;
        };
        scored.push((
            score + if empty_query { 5 } else { 3 },
            PopupItem {
                label: format!("/{name}"),
                detail: (*desc).to_owned(),
                badge: Some(badge),
                icon: *icon,
                action: action.clone(),
            },
        ));
    }

    if is_git && let Some(score) = match_score(query, "diff", "diff 打开右侧 Git 审查面板")
    {
        scored.push((
            score + if empty_query { 6 } else { 4 },
            PopupItem {
                label: "/diff".into(),
                detail: "打开右侧 Git 变更审查面板".into(),
                badge: Some("工作台"),
                icon: IconName::GitCompareArrows,
                action: PopupAction::Local(LocalCommand::OpenReview),
            },
        ));
    }

    scored.sort_by_key(|(score, _)| *score);
    scored.truncate(MAX_SLASH_POPUP_ITEMS);
    scored.into_iter().map(|(_, item)| item).collect()
}

pub(super) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(super) fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn base64_roundtrips_binary_payloads() {
        for payload in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
        ] {
            let encoded = encode_base64(payload);
            if payload.is_empty() {
                assert!(encoded.is_empty());
            } else {
                assert_eq!(decode_base64(&encoded).as_deref(), Some(payload));
            }
        }
    }

    #[::core::prelude::v1::test]
    fn detects_at_hash_and_slash_triggers_cleanly() {
        // @ triggers only at start or after whitespace
        assert_eq!(
            detect_trigger("@src/cli", "@src/cli".len()),
            Some(Trigger {
                kind: TriggerKind::Mention,
                range: 0.."@src/cli".len(),
                query: "src/cli".into(),
            })
        );
        assert_eq!(
            detect_trigger("查看 @src/cli", "查看 @src/cli".len()),
            Some(Trigger {
                kind: TriggerKind::Mention,
                range: "查看 ".len().."查看 @src/cli".len(),
                query: "src/cli".into(),
            })
        );
        assert_eq!(
            detect_trigger("第一行\n@src/cli", "第一行\n@src/cli".len()),
            Some(Trigger {
                kind: TriggerKind::Mention,
                range: "第一行\n".len().."第一行\n@src/cli".len(),
                query: "src/cli".into(),
            })
        );
        // Email addresses, Chinese text, or punctuation directly before @ must not trigger
        assert_eq!(detect_trigger("foo@bar.com", "foo@bar.com".len()), None);
        assert_eq!(detect_trigger("请看@会话:界面", "请看@会话:界面".len()), None);
        assert_eq!(detect_trigger("(@src", "(@src".len()), None);
        // / triggers only at start or after whitespace, not inside paths, Chinese text, or URLs
        assert_eq!(
            detect_trigger("/rev", 4),
            Some(Trigger {
                kind: TriggerKind::Slash,
                range: 0..4,
                query: "rev".into(),
            })
        );
        assert_eq!(
            detect_trigger("hello /plan", "hello /plan".len()),
            Some(Trigger {
                kind: TriggerKind::Slash,
                range: "hello ".len().."hello /plan".len(),
                query: "plan".into(),
            })
        );
        assert_eq!(
            detect_trigger("第一行\n/plan", "第一行\n/plan".len()),
            Some(Trigger {
                kind: TriggerKind::Slash,
                range: "第一行\n".len().."第一行\n/plan".len(),
                query: "plan".into(),
            })
        );
        assert_eq!(detect_trigger("src/cli.rs", "src/cli.rs".len()), None);
        assert_eq!(detect_trigger("中文/plan", "中文/plan".len()), None);
        assert_eq!(
            detect_trigger("https://example.com", "https://example.com".len()),
            None
        );
        // Hash triggers before space, closes once space is typed (e.g. markdown heading)
        assert_eq!(
            detect_trigger("#chg", 4),
            Some(Trigger {
                kind: TriggerKind::Context,
                range: 0..4,
                query: "chg".into(),
            })
        );
        assert_eq!(detect_trigger("# 标题", "# 标题".len()), None);
    }

    #[::core::prelude::v1::test]
    fn mention_after_chinese_text_and_space_uses_byte_offsets() {
        let text = "请看 @会话:界面";
        let trigger = detect_trigger(text, text.len()).unwrap();
        assert_eq!(trigger.range, "请看 ".len()..text.len());
        assert_eq!(trigger.query, "会话:界面");
    }

    #[::core::prelude::v1::test]
    fn builds_context_and_slash_candidates() {
        let files = vec![
            WorkspaceEntry {
                path: "src/cli.rs".into(),
                name: "cli.rs".into(),
                is_dir: false,
            },
            WorkspaceEntry {
                path: "README.md".into(),
                name: "README.md".into(),
                is_dir: false,
            },
        ];
        let slash = detect_trigger("/rev", 4).unwrap();
        let slash_items = build_slash_items(
            &slash.query,
            Agent::AntigravityChat,
            true,
            &[AvailableCommand::new("review-pr", "Review PR")],
        );
        assert!(slash_items.iter().any(|item| item.label == "/review-pr"));
        assert!(slash_items.iter().any(|item| item.label == "/review"));

        let context = detect_trigger("#branch", 7).unwrap();
        let context_items =
            build_context_items(&context.query, true, "main", &[], &files, &[], &[]);
        assert!(context_items.iter().any(|item| item.label.contains("main")));
    }

    #[::core::prelude::v1::test]
    fn codex_slash_popup_prioritizes_commands_over_many_skills_and_matches_skills_on_query() {
        let mut available = Vec::new();
        for (name, desc, kind) in [
            ("compact", "压缩上下文", "command"),
            ("review", "原生代码审查", "command"),
            ("goal", "管理会话目标", "command"),
            ("shell", "执行 Shell 命令", "command"),
            ("status", "查看会话状态", "command"),
            ("mcp", "查看 MCP 状态", "command"),
        ] {
            let mut meta = serde_json::Map::new();
            meta.insert("kind".into(), serde_json::Value::String(kind.into()));
            available.push(AvailableCommand::new(name, desc).meta(meta));
        }
        for i in 0..20 {
            let mut meta = serde_json::Map::new();
            meta.insert("kind".into(), serde_json::Value::String("skill".into()));
            available.push(
                AvailableCommand::new(format!("skill-{i:02}"), format!("Skill #{i}")).meta(meta),
            );
        }

        // Empty query ("/"): native Codex commands appear first, not crowded out by 20 skills
        let all_items = build_slash_items("", Agent::CodexChat, true, &available);
        assert_eq!(all_items[0].label, "/compact");
        assert_eq!(all_items[0].badge, Some("Codex"));
        assert_eq!(all_items[0].action, PopupAction::Insert("/compact".into()));
        let review_item = all_items.iter().find(|i| i.label == "/review").unwrap();
        assert_eq!(review_item.badge, Some("Codex"));
        assert_eq!(review_item.action, PopupAction::Insert("/review ".into()));
        // Workbench commands AND skills are both reachable (scrollable up to 64 items)
        assert!(all_items.iter().any(|i| i.label == "/diff"));
        assert!(all_items.iter().any(|i| i.label == "$skill-19"));

        // Filtered query ("/skill-17"): matching skill rises to #1 and inserts "$skill-17 "
        let filtered = build_slash_items("skill-17", Agent::CodexChat, true, &available);
        assert_eq!(filtered[0].label, "$skill-17");
        assert_eq!(filtered[0].badge, Some("Skill"));
        assert_eq!(filtered[0].action, PopupAction::Insert("$skill-17 ".into()));
    }
}
