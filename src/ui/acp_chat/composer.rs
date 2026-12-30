use crate::{
    agent::Agent,
    git::{self, Area},
    store::{Bot, Conversation},
};
use agent_client_protocol::v1::schema::AvailableCommand;
use gpui::{
    Context, EntityInputHandler as _, Window, assets::IconName, component::input::TextareaState,
};
use std::{
    collections::VecDeque,
    ops::Range,
    path::{Path, PathBuf},
};
use yi_session::{i18n::t, tf};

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
            Self::Mention => t("@ Search Workbench", "@ 搜索工作台"),
            Self::Context => t(
                "# Reference Context (Changes / Sessions / Bots)",
                "# 引用上下文（变更 / 会话 / Bot）",
            ),
            Self::Slash => t("/ Commands & Skills", "/ 命令与技能"),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ListNewlineEdit {
    Insert(String),
    ClearEmptyItem(Range<usize>),
}

struct MarkdownListLine<'a> {
    next_prefix: String,
    content: &'a str,
}

fn is_inside_fenced_code_block(before: &str) -> bool {
    let mut fence: Option<(u8, usize)> = None;
    for raw_line in before.lines() {
        let line = raw_line.trim_start();
        let bytes = line.as_bytes();
        let Some(&first) = bytes.first() else {
            continue;
        };
        if !matches!(first, b'`' | b'~') {
            continue;
        }
        let run_len = bytes.iter().take_while(|&&b| b == first).count();
        if run_len < 3 {
            continue;
        }
        let rest = &line[run_len..];
        match fence {
            None => {
                if first == b'`' && rest.contains('`') {
                    continue;
                }
                fence = Some((first, run_len));
            }
            Some((open_ch, open_len)) => {
                if first == open_ch && run_len >= open_len && rest.trim().is_empty() {
                    fence = None;
                }
            }
        }
    }
    fence.is_some()
}

fn parse_markdown_list_line(line: &str) -> Option<MarkdownListLine<'_>> {
    let indent_len = line
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    let indent = &line[..indent_len];
    let rest = &line[indent_len..];

    if let Some(&marker) = rest.as_bytes().first()
        && matches!(marker, b'-' | b'*' | b'+')
    {
        let after_marker = &rest[1..];
        let ws_len = after_marker
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        if ws_len == 0 {
            return None;
        }
        let trailing_ws = &after_marker[..ws_len];
        let content = &after_marker[ws_len..];
        if matches!(marker, b'-' | b'*')
            && !content.is_empty()
            && content
                .bytes()
                .all(|b| b == marker || matches!(b, b' ' | b'\t'))
            && content.bytes().filter(|&b| b == marker).count() >= 2
        {
            return None;
        }
        return Some(MarkdownListLine {
            next_prefix: format!("{indent}{}{trailing_ws}", marker as char),
            content,
        });
    }

    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 || digits_len > 9 {
        return None;
    }
    let next_num = rest[..digits_len].parse::<u64>().ok()?.checked_add(1)?;
    let after_dot = rest[digits_len..].strip_prefix('.')?;
    let ws_len = after_dot
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    if ws_len == 0 {
        return None;
    }
    let trailing_ws = &after_dot[..ws_len];
    let content = &after_dot[ws_len..];

    Some(MarkdownListLine {
        next_prefix: format!("{indent}{next_num}.{trailing_ws}"),
        content,
    })
}

pub(in crate::ui) fn markdown_list_newline_edit(
    text: &str,
    cursor: usize,
) -> Option<ListNewlineEdit> {
    if cursor == 0 || cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let prev_line_end = text[..cursor].strip_suffix('\n')?.len();
    let prev_line_start = text[..prev_line_end].rfind('\n').map_or(0, |idx| idx + 1);
    if is_inside_fenced_code_block(&text[..prev_line_start]) {
        return None;
    }
    let prev_line = text[prev_line_start..prev_line_end]
        .strip_suffix('\r')
        .unwrap_or(&text[prev_line_start..prev_line_end]);
    let parsed = parse_markdown_list_line(prev_line)?;
    if parsed.content.trim().is_empty() {
        let after_cursor_line = text[cursor..].split('\n').next().unwrap_or("");
        let after_cursor_line = after_cursor_line
            .strip_suffix('\r')
            .unwrap_or(after_cursor_line);
        return after_cursor_line
            .trim()
            .is_empty()
            .then_some(ListNewlineEdit::ClearEmptyItem(prev_line_start..cursor));
    }
    Some(ListNewlineEdit::Insert(parsed.next_prefix))
}

pub(in crate::ui) fn continue_markdown_list_on_enter(
    input: &mut TextareaState,
    w: &mut Window,
    cx: &mut Context<TextareaState>,
) -> bool {
    if !input.is_editable()
        || !input.selected_range().is_empty()
        || input.marked_text_range(w, cx).is_some()
    {
        return false;
    }
    let text = input.value();
    let cursor = input.cursor();
    let Some(edit) = markdown_list_newline_edit(&text, cursor) else {
        return false;
    };
    match edit {
        ListNewlineEdit::Insert(prefix) => {
            input.insert(prefix, w, cx);
        }
        ListNewlineEdit::ClearEmptyItem(range) => {
            input.set_selected_range(range, cx);
            input.replace("", w, cx);
        }
    }
    true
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
        let mut entries: Vec<_> = read_dir
            .flatten()
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let sort_key = crate::ui::file_tree::file_name_sort_key(&name);
                (sort_key, name, entry)
            })
            .collect();
        entries.sort_unstable_by(|(a_key, a_name, _), (b_key, b_name, _)| {
            a_key.cmp(b_key).then_with(|| a_name.cmp(b_name))
        });
        for (_, name, entry) in entries {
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
                detail: tf!(
                    "Reference {} uncommitted changed files",
                    "引用当前 {} 个未提交变更文件",
                    git_files.len()
                ),
                badge: Some("Git"),
                icon: IconName::GitCompareArrows,
                action: PopupAction::Insert(tf!(
                    "Changed files: {summary} ",
                    "当前变更文件：{summary} "
                )),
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
                detail: t("Reference current Git branch", "引用当前 Git 分支名").into(),
                badge: Some("Git"),
                icon: IconName::GitBranch,
                action: PopupAction::Insert(tf!(
                    "Current branch `{branch}` ",
                    "当前分支 `{branch}` "
                )),
            },
        ));
    }
    for file in git_files {
        let Some(score) = match_score(query, &file.path, &format!("{} {}", file.status, file.path))
        else {
            continue;
        };
        let area = match file.area {
            Area::Staged => t("Staged", "已暂存"),
            Area::Working => t("Unstaged", "未暂存"),
            Area::Untracked => t("Untracked", "未跟踪"),
        };
        scored.push((
            score + 5,
            PopupItem {
                label: file.path.clone(),
                detail: format!("{area} · {}", file.status),
                badge: Some(t("Change", "变更")),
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
                badge: Some(t("Session", "会话")),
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
                    badge: Some(t("File", "文件")),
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
    workbench_skills: &[AvailableCommand],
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

    for skill in workbench_skills {
        let name = &skill.name;
        let search = format!("{name} {}", skill.description);
        if let Some(score) = match_score(query, name, &search) {
            scored.push((
                score + if empty_query { 12 } else { 2 },
                PopupItem {
                    label: format!("[skill:{name}]"),
                    detail: skill.description.clone(),
                    badge: Some(t("Skill · This turn", "工作台技能 · 仅本轮")),
                    icon: IconName::Sparkles,
                    action: PopupAction::Insert(format!("[skill:{name}] ")),
                },
            ));
        }
    }

    // 2. Built-in workbench & common agent slash commands
    let builtins: &[(&str, &str, &str, IconName, PopupAction)] = &[
        (
            "plan",
            t(
                "Analyze requirements and create a detailed plan before making changes",
                "先分析需求并制定详细方案，确认后再动手",
            ),
            t("Prompt", "提示"),
            IconName::ClipboardList,
            PopupAction::Insert(
                t(
                    "Please analyze the requirements and present an implementation plan before modifying any code.",
                    "请先分析需求并给出实现计划，待我确认后再修改代码。",
                )
                .into(),
            ),
        ),
        (
            "review",
            t(
                "Review workspace changes and point out potential issues",
                "审查当前工作区的代码改动并指出潜在问题",
            ),
            t("Prompt", "提示"),
            IconName::GitCompareArrows,
            PopupAction::Insert(
                t(
                    "Please review the code changes in the current workspace and point out potential bugs, edge cases, and improvements.",
                    "请审查当前工作区的代码变更，指出潜在 Bug、边界问题和改进建议。",
                )
                .into(),
            ),
        ),
        (
            "explain",
            t(
                "Explain code structure, data flow, and key implementation details",
                "解释代码结构、数据流和关键实现细节",
            ),
            t("Prompt", "提示"),
            IconName::BookOpen,
            PopupAction::Insert(
                t(
                    "Please explain the logic and key implementation details of the following code:",
                    "请解释以下代码的逻辑与关键实现：",
                )
                .into(),
            ),
        ),
        (
            "fix",
            t(
                "Identify root causes and fix errors or unexpected behavior",
                "定位根因并修复报错或异常行为",
            ),
            t("Prompt", "提示"),
            IconName::Wrench,
            PopupAction::Insert(
                t(
                    "Please investigate the root cause and fix the following issue:",
                    "请排查根因并修复以下问题：",
                )
                .into(),
            ),
        ),
        (
            "test",
            t(
                "Run tests and add necessary unit test cases",
                "运行测试并补充必要的单元测试用例",
            ),
            t("Prompt", "提示"),
            IconName::Check,
            PopupAction::Insert(
                t(
                    "Please run the relevant tests, add necessary unit tests, and ensure everything passes.",
                    "请运行相关测试，补充必要的单元测试，并确认全部通过。",
                )
                .into(),
            ),
        ),
        (
            "compact",
            t(
                "Compact or summarize the current conversation context",
                "压缩或总结当前对话上下文",
            ),
            t("Command", "命令"),
            IconName::Minimize2,
            PopupAction::Insert("/compact ".into()),
        ),
        (
            "new",
            t(
                "Start a new session in the current workspace",
                "在当前工作区新建一个会话",
            ),
            t("Workbench", "工作台"),
            IconName::Plus,
            PopupAction::Local(LocalCommand::NewSession),
        ),
        (
            "clear",
            t(
                "Clear the current input box and attachments",
                "清空当前输入框内容和附件",
            ),
            t("Workbench", "工作台"),
            IconName::Trash,
            PopupAction::Local(LocalCommand::ClearInput),
        ),
        (
            "files",
            t("Open the Files panel on the right", "打开右侧文件浏览面板"),
            t("Workbench", "工作台"),
            IconName::Folder,
            PopupAction::Local(LocalCommand::OpenFiles),
        ),
        (
            "terminal",
            t("Open the Terminal panel on the right", "打开右侧终端面板"),
            t("Workbench", "工作台"),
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

    if is_git
        && let Some(score) = match_score(
            query,
            "diff",
            "diff open git review panel 打开右侧 Git 审查面板",
        )
    {
        scored.push((
            score + if empty_query { 6 } else { 4 },
            PopupItem {
                label: "/diff".into(),
                detail: t(
                    "Open the Git diff review panel",
                    "打开右侧 Git 变更审查面板",
                )
                .into(),
                badge: Some(t("Workbench", "工作台")),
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
        assert_eq!(
            detect_trigger("请看@会话:界面", "请看@会话:界面".len()),
            None
        );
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
            &[AvailableCommand::new("review-pr", "工作台审查")],
        );
        assert!(slash_items.iter().any(|item| item.label == "/review-pr"));
        assert!(
            slash_items
                .iter()
                .any(|item| item.action == PopupAction::Insert("[skill:review-pr] ".into()))
        );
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
        let all_items = build_slash_items("", Agent::CodexChat, true, &available, &[]);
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
        let filtered = build_slash_items("skill-17", Agent::CodexChat, true, &available, &[]);
        assert_eq!(filtered[0].label, "$skill-17");
        assert_eq!(filtered[0].badge, Some("Skill"));
        assert_eq!(filtered[0].action, PopupAction::Insert("$skill-17 ".into()));
    }

    #[::core::prelude::v1::test]
    fn markdown_list_newline_continues_ordered_and_unordered_items() {
        let sample = "1. 去掉“安全联锁”，怎么老喜欢强调这个\n";
        assert_eq!(
            markdown_list_newline_edit(sample, sample.len()),
            Some(ListNewlineEdit::Insert("2. ".into()))
        );
        assert_eq!(
            markdown_list_newline_edit("9. 第九项\n", "9. 第九项\n".len()),
            Some(ListNewlineEdit::Insert("10. ".into()))
        );
        assert_eq!(
            markdown_list_newline_edit("  1. 缩进项\n", "  1. 缩进项\n".len()),
            Some(ListNewlineEdit::Insert("  2. ".into()))
        );
        assert_eq!(
            markdown_list_newline_edit("\t2. Tab item\n", "\t2. Tab item\n".len()),
            Some(ListNewlineEdit::Insert("\t3. ".into()))
        );
        assert_eq!(
            markdown_list_newline_edit("- 你好\n", "- 你好\n".len()),
            Some(ListNewlineEdit::Insert("- ".into()))
        );
        assert_eq!(
            markdown_list_newline_edit("  - 缩进无序\n", "  - 缩进无序\n".len()),
            Some(ListNewlineEdit::Insert("  - ".into()))
        );
        assert_eq!(
            markdown_list_newline_edit("* 星号项\n", "* 星号项\n".len()),
            Some(ListNewlineEdit::Insert("* ".into()))
        );
        assert_eq!(
            markdown_list_newline_edit("+ 加号项\n", "+ 加号项\n".len()),
            Some(ListNewlineEdit::Insert("+ ".into()))
        );
        // Splitting an existing item in the middle inserts the next marker before the split tail
        let split = "1. 第一点\n第二点";
        assert_eq!(
            markdown_list_newline_edit(split, "1. 第一点\n".len()),
            Some(ListNewlineEdit::Insert("2. ".into()))
        );
        let split_bullet = "- 你好\n世界";
        assert_eq!(
            markdown_list_newline_edit(split_bullet, "- 你好\n".len()),
            Some(ListNewlineEdit::Insert("- ".into()))
        );
    }

    #[::core::prelude::v1::test]
    fn markdown_list_newline_exits_empty_items_and_skips_non_markdown_lists() {
        let empty_ordered = "1. 第一点\n2. \n";
        assert_eq!(
            markdown_list_newline_edit(empty_ordered, empty_ordered.len()),
            Some(ListNewlineEdit::ClearEmptyItem(
                "1. 第一点\n".len()..empty_ordered.len()
            ))
        );
        let empty_bullet = "- 你好\n- \n";
        assert_eq!(
            markdown_list_newline_edit(empty_bullet, empty_bullet.len()),
            Some(ListNewlineEdit::ClearEmptyItem(
                "- 你好\n".len()..empty_bullet.len()
            ))
        );
        // If there is text after the cursor on the new line, do not delete the marker on the previous line
        let marker_before_tail = "2. \n第二点";
        assert_eq!(
            markdown_list_newline_edit(marker_before_tail, "2. \n".len()),
            None
        );
        // Non-Markdown formats, thematic breaks, decimals, filenames, dates, and plain text must not match
        for text in [
            "1.去掉安全联锁\n",
            "1、第一项\n",
            "1．第一项\n",
            "1) first\n",
            "(1) first\n",
            "（1）第一项\n",
            "-你好\n",
            "--flag\n",
            "---\n",
            "- - -\n",
            "* * *\n",
            "1.5\n",
            "1.0版本\n",
            "1.rs\n",
            "2026.12.22\n",
            "普通文本\n",
            "1234567890. 太多位\n",
        ] {
            assert_eq!(
                markdown_list_newline_edit(text, text.len()),
                None,
                "{text:?}"
            );
        }
        // Inside a fenced code block, do not auto-continue; once closed, resume normal behavior
        let inside_fence = "```\n1. inside code\n";
        assert_eq!(
            markdown_list_newline_edit(inside_fence, inside_fence.len()),
            None
        );
        let after_fence = "```\ncode\n```\n- outside code\n";
        assert_eq!(
            markdown_list_newline_edit(after_fence, after_fence.len()),
            Some(ListNewlineEdit::Insert("- ".into()))
        );
    }

    #[gpui::test]
    fn composer_auto_numbers_ordered_lists_on_newline(cx: &mut gpui::TestAppContext) {
        use super::super::Phase;
        use crate::{
            store::{Group, GroupMember, SessionLaunch, Store},
            ui::{Workspace, settings::SendKey},
        };
        use gpui::Focusable as _;
        use uuid::Uuid;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let group = Group {
            id: Uuid::new_v4(),
            name: "协作".into(),
            members: [GroupMember {
                slug: GroupMember::new_slug(),
                name: "秘书".into(),
            }]
            .into(),
            host: None,
        };
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let main_slug = store.library.session().unwrap().slug.clone();
        let area_id = store.library.workspace().unwrap().id.clone();
        store
            .create_session(
                &area_id,
                "chat-side-test".into(),
                "侧边会话".into(),
                Agent::AntigravityChat,
                SessionLaunch::Helper {
                    parent: main_slug.clone(),
                    allow_delegation: false,
                    side_chat: true,
                },
            )
            .unwrap();
        store.library.projects[0].workspaces[0]
            .groups
            .push(group.clone());
        let initial_library = store.library.clone();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.view.library = initial_library;
            ws.chats
                .tasks
                .entry(main_slug.clone())
                .or_default()
                .core
                .phase = Phase::Idle;
            ws.chats
                .tasks
                .entry("chat-side-test".into())
                .or_default()
                .core
                .phase = Phase::Idle;
            ws.settings.general.send_key = SendKey::Enter;
            ws.chats.set_send_key(SendKey::Enter, w, cx);
            ws.open_side_chat_session("chat-side-test", false, w, cx);
            ws.chats.input.focus_handle(cx).focus(w, cx);
            ws
        });

        // 1. Main composer with SendKey::Enter (Shift+Enter inserts newline + next number)
        let main_input = workspace.read_with(cx, |ws, _| ws.chats.input.clone());
        cx.simulate_input("1. 去掉“安全联锁”，怎么老喜欢强调这个");
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        main_input.read_with(cx, |input, _| {
            assert_eq!(input.value(), "1. 去掉“安全联锁”，怎么老喜欢强调这个\n2. ");
            assert_eq!(input.cursor(), input.value().len());
        });

        // Undo right after Shift+Enter reverts only the auto-inserted "2. "
        cx.simulate_keystrokes("ctrl-z");
        cx.run_until_parked();
        assert_eq!(
            main_input.read_with(cx, |input, _| input.value()),
            "1. 去掉“安全联锁”，怎么老喜欢强调这个\n"
        );

        // Continue numbering and exit on empty item
        cx.simulate_keystrokes("backspace shift-enter");
        cx.simulate_input("第二点");
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(
            main_input.read_with(cx, |input, _| input.value()),
            "1. 去掉“安全联锁”，怎么老喜欢强调这个\n2. 第二点\n3. "
        );
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        main_input.read_with(cx, |input, _| {
            assert_eq!(
                input.value(),
                "1. 去掉“安全联锁”，怎么老喜欢强调这个\n2. 第二点\n"
            );
            assert_eq!(input.cursor(), input.value().len());
        });

        // 2. Main composer with SendKey::ControlEnter (plain Enter inserts newline + next number)
        workspace.update_in(cx, |ws, w, cx| {
            ws.settings.general.send_key = SendKey::ControlEnter;
            ws.chats.set_send_key(SendKey::ControlEnter, w, cx);
            ws.chats.input.update(cx, |input, cx| {
                input.set_value("", w, cx);
            });
            ws.chats.input.focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_input("1. 第一条");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            main_input.read_with(cx, |input, _| input.value()),
            "1. 第一条\n2. "
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            main_input.read_with(cx, |input, _| input.value()),
            "1. 第一条\n"
        );

        // 3. Side chat composer (unordered bullet list + exit on empty bullet)
        let side_input = workspace.read_with(cx, |ws, _| ws.chats.side_input.clone());
        workspace.update_in(cx, |ws, w, cx| {
            ws.settings.general.send_key = SendKey::Enter;
            ws.chats.set_send_key(SendKey::Enter, w, cx);
            ws.chats.side_input.focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_input("- 你好");
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        assert_eq!(
            side_input.read_with(cx, |input, _| input.value()),
            "- 你好\n- "
        );
        cx.simulate_input("你好");
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        assert_eq!(
            side_input.read_with(cx, |input, _| input.value()),
            "- 你好\n- 你好\n- "
        );
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        assert_eq!(
            side_input.read_with(cx, |input, _| input.value()),
            "- 你好\n- 你好\n"
        );

        // 4. Group composer preserves inline @mention tokens while auto-numbering
        let group_input = workspace.read_with(cx, |ws, _| ws.groups.input.clone());
        store.select_group(Some(group.id)).unwrap();
        workspace.update_in(cx, |ws, _w, cx| {
            ws.view.library = store.library;
            ws.groups
                .input
                .update(cx, |input, cx| input.set_submit_on_enter(true, cx));
            cx.notify();
        });
        cx.run_until_parked();
        workspace.update_in(cx, |ws, w, cx| {
            ws.groups.input.focus_handle(cx).focus(w, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("@秘");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("1. 群里第一件事");
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        group_input.read_with(cx, |input, _| {
            assert_eq!(input.value(), "@秘书 \n1. 群里第一件事\n2. ");
            assert_eq!(input.tokens().len(), 1);
        });
    }
}
