use super::*;
use crate::memory::{MemoryScope, MemoryStore};
use gpui::{
    assets::IconName,
    component::input::{InlineToken, InputContent},
};
use std::rc::Rc;

#[derive(Clone, Copy)]
struct Category {
    en: &'static str,
    zh: &'static str,
    icon: IconName,
    detail_en: &'static str,
    detail_zh: &'static str,
}

impl Category {
    const fn new(
        en: &'static str,
        zh: &'static str,
        icon: IconName,
        detail_en: &'static str,
        detail_zh: &'static str,
    ) -> Self {
        Self {
            en,
            zh,
            icon,
            detail_en,
            detail_zh,
        }
    }

    fn name(self) -> &'static str {
        t(self.en, self.zh)
    }

    fn detail(self) -> &'static str {
        t(self.detail_en, self.detail_zh)
    }

    fn matches_prefix(self, prefix: &str) -> bool {
        self.en.eq_ignore_ascii_case(prefix) || self.zh.eq_ignore_ascii_case(prefix)
    }

    fn strip_name(self, text: &str) -> Option<&str> {
        text.strip_prefix(self.zh)
            .or_else(|| text.strip_prefix(self.en))
    }
}

const SESSION: Category = Category::new(
    "Session",
    "会话",
    IconName::MessageSquare,
    "All workspaces, side chats, group members, and archived sessions",
    "所有工作区、协作会话、群成员和已归档会话",
);
const MODEL: Category = Category::new(
    "Model",
    "模型",
    IconName::Sparkles,
    "Search by name or ID, or type @Codex:<model-id>",
    "按名称或 ID 搜索，也可输入 @Codex:模型ID",
);
const AGENT: Category = Category::new(
    "Agent",
    "智能体",
    IconName::Zap,
    "Antigravity, Codex, OpenCode, CodeBuddy",
    "Antigravity、Codex、OpenCode、CodeBuddy",
);
const FILE: Category = Category::new(
    "File",
    "文件",
    IconName::File,
    "Files and directories in the current workspace",
    "当前工作区的文件和目录",
);
const TERMINAL: Category = Category::new(
    "Terminal",
    "终端",
    IconName::SquareTerminal,
    "Open terminal tabs across all workspaces",
    "所有工作区已打开的终端标签页",
);
const BOT: Category = Category::new("Bot", "Bot", IconName::Bot, "Global bots", "全局 Bot");
const GROUP: Category = Category::new(
    "Group",
    "群聊",
    IconName::MessageSquare,
    "Group chats across all projects",
    "所有项目的群聊",
);
const PROJECT: Category = Category::new(
    "Project",
    "项目",
    IconName::Folder,
    "Project names and paths",
    "项目名称和路径",
);
const WORKSPACE: Category = Category::new(
    "Workspace",
    "工作区",
    IconName::FolderTree,
    "Workspace names, IDs, and directories",
    "工作区名称、ID 和目录",
);
const GIT: Category = Category::new(
    "Git",
    "Git",
    IconName::GitBranch,
    "Branches, recent commits, and changes",
    "分支、最近提交和变更",
);
const MESSAGE: Category = Category::new(
    "Message",
    "消息",
    IconName::FileText,
    "Message excerpts from loaded sessions and groups",
    "已加载会话和群聊的消息摘录",
);
const MEMORY: Category = Category::new(
    "Memory",
    "记忆",
    IconName::Brain,
    "Global, project, and bot memory excerpts",
    "全局、项目和 Bot 的记忆摘录",
);
const PLAN: Category = Category::new(
    "Plan",
    "计划",
    IconName::ClipboardList,
    "Tasks and plan documents in the current session",
    "当前会话的任务和计划文档",
);
const COMMAND: Category = Category::new(
    "Skill",
    "技能",
    IconName::Wrench,
    "Skills and commands provided by the current agent",
    "当前智能体提供的技能和命令",
);
const CATEGORIES: &[Category] = &[
    SESSION, MODEL, AGENT, FILE, TERMINAL, BOT, GROUP, PROJECT, WORKSPACE, GIT, MESSAGE, MEMORY,
    PLAN, COMMAND,
];

pub(super) fn categories(ws: &Workspace) -> Rc<[Row]> {
    let visible = if ws.connection.is_some() {
        &[SESSION, MODEL, AGENT, BOT, PROJECT, WORKSPACE, MESSAGE][..]
    } else {
        CATEGORIES
    };
    visible
        .iter()
        .map(|&category| {
            let name = category.name();
            Row::Ready(PopupItem {
                label: name.into(),
                detail: category.detail().into(),
                badge: None,
                icon: category.icon,
                action: PopupAction::Insert(format!("@{name}:")),
            })
        })
        .collect()
}

struct Query<'a> {
    category: Option<&'static Category>,
    provider: Option<Agent>,
    term: &'a str,
}

impl<'a> Query<'a> {
    fn parse(query: &'a str) -> Self {
        let (prefix, term) = query.split_once([':', '：']).unwrap_or(("", query));
        let provider = Agent::ALL
            .into_iter()
            .find(|a| a.name().eq_ignore_ascii_case(prefix));
        let category = CATEGORIES.iter().find(|c| c.matches_prefix(prefix));
        let term = if provider.is_some() || category.is_some() {
            term
        } else {
            query
        };
        Self {
            category,
            provider,
            term,
        }
    }

    fn includes(&self, category: Category) -> bool {
        self.provider.is_none() && self.category.is_none_or(|c| c.en == category.en)
    }
}

fn single_line(text: &str) -> String {
    text.replace(
        |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'),
        " ",
    )
    .replace("」 ", "」　")
}

fn excerpt(text: &str, limit: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", single_line(&text[..end])),
        None => single_line(text),
    }
}

fn title(text: &str) -> &str {
    let body = text.strip_suffix("」 ").unwrap_or(text);
    let Some((kind, _)) = body.split_once('「') else {
        return body;
    };
    let field = match kind {
        "@Session" | "@会话" | "@Message" | "@消息" if body.contains(" · group_id=") => {
            " · group_id="
        }
        "@Session" | "@会话" | "@Message" | "@消息" => " · session_id=",
        "@Group" | "@群聊" => " · group_id=",
        "@Workspace" | "@工作区" => " · workspace_id=",
        "@Terminal" | "@终端" if body.contains(" · workspace_id=") => " · workspace_id=",
        "@Terminal" | "@终端" => " · terminal_id=",
        "@Bot" => " · bot_id=",
        "@Model" | "@模型" => " · model=",
        "@Memory" | "@记忆" => " · target=",
        _ => return body,
    };
    body.rsplit_once(field).map_or(body, |(label, _)| label)
}

pub(super) fn token(text: &str) -> InlineToken {
    let label = excerpt(&title(text).replacen('「', " ", 1), 36);
    InlineToken::new(text.to_owned(), text.to_owned()).with_label(label)
}

fn spans(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut end = 0;
    text.match_indices('@').filter_map(move |(start, _)| {
        if start < end {
            return None;
        }
        let rest = &text[start + 1..];
        let after_category = CATEGORIES
            .iter()
            .find_map(|category| category.strip_name(rest))?;
        let body = after_category.strip_prefix('「')?;
        let (value, tail) = body.split_once("」 ")?;
        if value.is_empty() || value.contains(char::is_control) {
            return None;
        }
        end = text.len() - tail.len();
        Some(start..end)
    })
}

pub(super) fn display(text: &str) -> std::borrow::Cow<'_, str> {
    let mut output = String::new();
    let mut end = 0;
    for range in spans(text) {
        output.push_str(&text[end..range.start]);
        end = range.end;
        output.push_str(title(&text[range]));
        output.push_str("」 ");
    }
    if end == 0 {
        return text.into();
    }
    output.push_str(&text[end..]);
    output.into()
}

pub(super) fn restore(
    input: &mut TextareaState,
    text: &str,
    w: &mut Window,
    cx: &mut Context<TextareaState>,
) {
    let mut content = InputContent::new(text);
    for range in spans(text) {
        let reference = &text[range.clone()];
        let Ok(next) = content.with_token(range, token(reference)) else {
            input.set_value(text, w, cx);
            input.set_selected_range(text.len()..text.len(), cx);
            return;
        };
        content = next;
    }
    input.set_value(content, w, cx);
    input.set_selected_range(text.len()..text.len(), cx);
}

struct Reference {
    category: Category,
    label: String,
    detail: String,
    value: String,
}

impl Reference {
    fn new(category: Category, label: &str, detail: String, value: String) -> Self {
        Self {
            category,
            label: single_line(label),
            detail,
            value,
        }
    }

    fn item(&self) -> PopupItem {
        let kind = self.category.name();
        PopupItem {
            label: self.label.clone(),
            detail: self.detail.clone(),
            badge: Some(kind),
            icon: self.category.icon,
            action: PopupAction::Reference(format!("@{kind}「{}」 ", single_line(&self.value))),
        }
    }
}

#[derive(Clone)]
pub(super) enum Row {
    Ready(PopupItem),
    Chat {
        slug: Rc<str>,
        generation: Uuid,
        index: usize,
        offset: usize,
    },
    Group {
        group: Uuid,
        round: Uuid,
        index: usize,
        reply: Option<usize>,
        offset: usize,
    },
}

impl Row {
    pub(super) fn resolve(&self, ws: &Workspace) -> Option<PopupItem> {
        let (text, offset, speaker, source, id) = match self {
            Self::Ready(item) => return Some(item.clone()),
            Self::Chat {
                slug,
                generation,
                index,
                offset,
            } => {
                let chat = ws
                    .chats
                    .tasks
                    .get(slug.as_ref())
                    .filter(|c| c.generation == *generation)?;
                let Entry::Message(role, _, text, _) = chat.entries.get(*index)? else {
                    return None;
                };
                let (_, _, session) = ws.view.library.session_workspace(slug)?;
                let speaker = match role {
                    RoleInChat::User => t("Me", "我"),
                    RoleInChat::Agent => session.agent.name(),
                    RoleInChat::Thought => return None,
                };
                (
                    text,
                    *offset,
                    speaker,
                    &session.name,
                    format!("session_id={slug}"),
                )
            }
            Self::Group {
                group,
                round,
                index,
                reply,
                offset,
            } => {
                let (_, source) = ws.view.library.group(*group)?;
                let turn = ws
                    .groups
                    .public_rounds(*group)
                    .get(*index)
                    .filter(|r| r.id == *round)?;
                let (speaker, text) = if let Some(index) = reply {
                    let reply = turn.replies.get(*index)?;
                    (&reply.name, &reply.text)
                } else {
                    (&turn.sender, &turn.text)
                };
                (
                    text,
                    *offset,
                    speaker.as_str(),
                    &source.name,
                    format!("group_id={group} · round_id={round}"),
                )
            }
        };
        let text = text.trim();
        let quote = if offset > 180 {
            let start = text
                .get(..offset)?
                .char_indices()
                .rev()
                .nth(39)
                .map_or(0, |(i, _)| i);
            format!("…{}", excerpt(&text[start..], 239))
        } else {
            excerpt(text, 240)
        };
        Some(
            Reference::new(
                MESSAGE,
                &quote,
                format!("{speaker} · {source} · {id}"),
                format!("{quote} · {speaker} · {id}"),
            )
            .item(),
        )
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    entries: Vec<Reference>,
    pub(super) matches: Rc<[Row]>,
    memory_task: Option<Task<()>>,
    memories: Option<Vec<Reference>>,
    probed_models: bool,
}

impl Catalog {
    pub(super) fn loading(&self) -> bool {
        self.memory_task.is_some()
    }

    fn collect(ws: &Workspace) -> Self {
        let mut catalog = Self::default();
        let library = &ws.view.library;
        let current = task(&ws.view);
        for project in &library.projects {
            let name = project.name();
            let dir = project.dir.display();
            if !project.scratch {
                catalog.entries.push(Reference::new(
                    PROJECT,
                    &name,
                    dir.to_string(),
                    format!("{name} · {dir}"),
                ));
            }
            for area in &project.workspaces {
                let origin = if project.scratch {
                    name.clone()
                } else {
                    format!("{name} / {}", area.name)
                };
                let dir = area.directory(project).display();
                catalog.entries.push(Reference::new(
                    WORKSPACE,
                    &area.name,
                    format!("{name} · {dir} · {}", area.id),
                    format!("{origin} · workspace_id={} · {dir}", area.id),
                ));
                for group in &area.groups {
                    let names = group
                        .members
                        .iter()
                        .map(|m| m.name.as_str())
                        .collect::<Vec<_>>()
                        .join(t(", ", "、"));
                    catalog.entries.push(Reference::new(
                        GROUP,
                        &group.name,
                        format!("{origin} · {names} · {}", group.id),
                        format!("{} · group_id={}", group.name, group.id),
                    ));
                }
                for session in area.sessions.iter().rev() {
                    catalog.add_session(ws, session, &origin);
                }
            }
        }
        for bot in &library.global_bots {
            catalog.entries.push(Reference::new(
                BOT,
                &bot.name,
                format!("{} · {}", bot.agent.name(), bot.id),
                format!("{} · bot_id={}", bot.name, bot.id),
            ));
        }
        if let Some(chat) = current.and_then(|t| ws.chats.tasks.get(&t.slug)) {
            catalog.add_chat(chat);
        }
        catalog.add_terminals(ws);
        if ws.view.is_git {
            catalog.add_git(&ws.view);
        }
        catalog
    }

    fn add_terminals(&mut self, ws: &Workspace) {
        if ws.terminals.is_empty() {
            return;
        }
        let mut areas: Vec<(PathBuf, Option<PathBuf>, String, String)> = Vec::new();
        for project in &ws.view.library.projects {
            let name = project.name();
            for area in &project.workspaces {
                let origin = if project.scratch {
                    name.clone()
                } else {
                    format!("{name} / {}", area.name)
                };
                let raw = area.directory(project);
                let canonical = raw.canonicalize().ok();
                areas.push((raw.to_path_buf(), canonical, origin, area.id.clone()));
            }
        }
        let area_for = |dir: &std::path::Path| -> Option<(&str, &str)> {
            areas
                .iter()
                .find(|(raw, canonical, _, _)| raw == dir || canonical.as_deref() == Some(dir))
                .map(|(_, _, origin, id)| (origin.as_str(), id.as_str()))
        };

        let mut dirs: Vec<&PathBuf> = ws.terminals.keys().collect();
        dirs.sort_by(|a, b| {
            let a_current = ws.view.work_dir.as_ref() == Some(*a);
            let b_current = ws.view.work_dir.as_ref() == Some(*b);
            b_current.cmp(&a_current).then_with(|| {
                let a_pos = areas
                    .iter()
                    .position(|(raw, canonical, _, _)| {
                        raw == *a || canonical.as_deref() == Some(a.as_path())
                    })
                    .unwrap_or(usize::MAX);
                let b_pos = areas
                    .iter()
                    .position(|(raw, canonical, _, _)| {
                        raw == *b || canonical.as_deref() == Some(b.as_path())
                    })
                    .unwrap_or(usize::MAX);
                a_pos.cmp(&b_pos).then_with(|| a.cmp(b))
            })
        });

        for dir in dirs {
            let Some(group) = ws.terminals.get(dir) else {
                continue;
            };
            let is_current_dir = ws.view.work_dir.as_ref() == Some(dir);
            let active_id = group.active_tab().map(|tab| tab.id);
            let area = area_for(dir);
            let fallback_origin = dir.display().to_string();
            for tab in &group.tabs {
                let update = tab.session.updates.borrow();
                let status = match update.status {
                    TerminalStatus::Starting => t("Starting", "启动中"),
                    TerminalStatus::Exited(_) => t("Exited", "已退出"),
                    TerminalStatus::Running if update.busy => t("Running", "运行中"),
                    TerminalStatus::Running => t("Idle", "空闲"),
                };
                let mut state = String::new();
                if is_current_dir && active_id == Some(tab.id) {
                    state.push_str(t("Current · ", "当前 · "));
                }
                state.push_str(status);
                state.push_str(" · ");
                let (origin, value) = match area {
                    Some((origin, workspace_id)) => (
                        origin,
                        format!(
                            "{} · {origin} · workspace_id={workspace_id} · terminal_id={}",
                            tab.title, tab.session.worker_id
                        ),
                    ),
                    None => (
                        fallback_origin.as_str(),
                        format!(
                            "{} · {fallback_origin} · terminal_id={}",
                            tab.title, tab.session.worker_id
                        ),
                    ),
                };
                let detail = format!(
                    "{state}{origin} · {} · {}",
                    tab.session.shell_name, tab.session.worker_id
                );
                self.entries
                    .push(Reference::new(TERMINAL, &tab.title, detail, value));
            }
        }
    }

    fn add_session(&mut self, ws: &Workspace, session: &Conversation, origin: &str) {
        let entries = &mut self.entries;
        let agent = session.agent.name();
        let slug = &session.slug;
        let mut state = String::new();
        if task(&ws.view).is_some_and(|t| t.slug == *slug) {
            state.push_str(t("Current · ", "当前 · "));
        }
        if session.archived {
            state.push_str(t("Archived · ", "已归档 · "));
        } else if session.closed && !session.is_group_member() {
            state.push_str(t("Closed · ", "已关闭 · "));
        }
        if session.side_chat {
            state.push_str(t("Side chat · ", "协作 · "));
        }
        let mut id = format!("session_id={slug}");
        if session.is_group_member()
            && let Some(group) = ws.view.library.member_group(slug)
        {
            state.push_str(&tf!("Group member · {} · ", "群成员 · {} · ", group.name));
            id = format!("group_id={} · member_id={slug}", group.id);
        }
        let mut detail = format!("{state}{origin} · {agent} · {slug}");
        if let Some(provider_id) = ws.chats.session_id(session) {
            detail.push_str(&format!(" · {provider_id}"));
        }
        entries.push(Reference::new(
            SESSION,
            &session.name,
            detail,
            format!("{} · {agent} · {id}", session.name),
        ));
    }

    fn add_messages(ws: &Workspace, term: &str, results: &mut Vec<(u32, Row)>) {
        let pattern = if term.is_empty() {
            None
        } else {
            let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(term))
                .case_insensitive(true)
                .build()
            else {
                return;
            };
            Some(pattern)
        };
        let score_text = |text: &str, source_score: Option<u32>| {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            let Some(pattern) = &pattern else {
                return Some((105, 0));
            };
            let Some(found) = pattern.find(text) else {
                return source_score.map(|score| (score + 5, 0));
            };
            let score = if found.len() == text.len() {
                5
            } else if found.start() == 0 {
                15
            } else {
                25
            };
            Some((score, found.start()))
        };
        for session in ws.view.library.sessions().filter(|s| !s.is_group_member()) {
            let Some(chat) = ws.chats.tasks.get(&session.slug) else {
                continue;
            };
            let slug: Rc<str> = session.slug.as_str().into();
            let score = |speaker: &str| {
                composer::match_score(
                    term,
                    "",
                    &format!(
                        "message 消息 {speaker} · {} · session_id={slug}",
                        session.name
                    ),
                )
            };
            let user = score(t("Me", "我"));
            let agent = score(session.agent.name());
            for (index, entry) in chat.entries.iter().enumerate().rev() {
                let Entry::Message(role, _, text, _) = entry else {
                    continue;
                };
                let source_score = match role {
                    RoleInChat::User => user,
                    RoleInChat::Agent => agent,
                    RoleInChat::Thought => continue,
                };
                if let Some((score, offset)) = score_text(text, source_score) {
                    results.push((
                        score,
                        Row::Chat {
                            slug: slug.clone(),
                            generation: chat.generation,
                            index,
                            offset,
                        },
                    ));
                }
            }
        }
        for (_, _, group) in ws.view.library.groups() {
            let source = format!("message 消息 {} · group_id={}", group.name, group.id);
            let source_score = composer::match_score(term, "", &source);
            for (index, round) in ws.groups.public_rounds(group.id).iter().enumerate().rev() {
                let round_score = source_score.or_else(|| {
                    let mut buffer = Uuid::encode_buffer();
                    let id = round.id.as_hyphenated().encode_lower(&mut buffer);
                    pattern.as_ref()?.is_match(id).then_some(40)
                });
                let mut add = |speaker: &str, text: &str, reply| {
                    let metadata =
                        round_score.or_else(|| pattern.as_ref()?.is_match(speaker).then_some(40));
                    if let Some((score, offset)) = score_text(text, metadata) {
                        results.push((
                            score,
                            Row::Group {
                                group: group.id,
                                round: round.id,
                                index,
                                reply,
                                offset,
                            },
                        ));
                    }
                };
                for (j, reply) in round.replies.iter().enumerate().rev() {
                    add(&reply.name, &reply.text, Some(j));
                }
                add(&round.sender, &round.text, None);
            }
        }
    }

    fn add_chat(&mut self, chat: &Chat) {
        let entries = &mut self.entries;
        for command in &chat.available_commands {
            entries.push(Reference::new(
                COMMAND,
                &command.name,
                command.description.clone(),
                command.name.clone(),
            ));
        }
        for plan in &chat.plan.plans {
            match &plan.content {
                plan::PlanContent::Checklist(items) => {
                    for item in items {
                        let text = excerpt(&item.content, 240);
                        entries.push(Reference::new(
                            PLAN,
                            &text,
                            format!("{:?}", item.status),
                            text.clone(),
                        ));
                    }
                }
                plan::PlanContent::Markdown { content, path } => {
                    let text = excerpt(content, 240);
                    let path = path
                        .as_ref()
                        .map_or_else(|| plan.id.clone(), |p| p.display().to_string());
                    entries.push(Reference::new(
                        PLAN,
                        &text,
                        path.clone(),
                        format!("{text} · {path}"),
                    ));
                }
            }
        }
    }

    fn add_git(&mut self, view: &View) {
        let entries = &mut self.entries;
        for branch in std::iter::once(&view.branch)
            .chain(view.branches.iter().filter(|b| **b != view.branch))
            .filter(|b| !b.is_empty())
        {
            let detail = if branch == &view.branch {
                t("Current branch", "当前分支")
            } else {
                t("Branch", "分支")
            };
            entries.push(Reference::new(
                GIT,
                branch,
                detail.into(),
                tf!("Branch {branch}", "分支 {branch}"),
            ));
        }
        for commit in &view.commits {
            entries.push(Reference::new(
                GIT,
                &commit.subject,
                tf!("Commit {} · {}", "提交 {} · {}", commit.hash, commit.time),
                tf!(
                    "Commit {} · {}",
                    "提交 {} · {}",
                    commit.hash,
                    commit.subject
                ),
            ));
        }
        if !view.files.is_empty() {
            let paths = view
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>()
                .join(t(", ", "、"));
            entries.push(Reference::new(
                GIT,
                "git-changes",
                tf!("{} current changes", "当前 {} 项变更", view.files.len()),
                tf!("Current changes · {paths}", "当前变更 · {paths}"),
            ));
            for file in &view.files {
                entries.push(Reference::new(
                    GIT,
                    &file.path,
                    tf!("Change · {}", "变更 · {}", file.status),
                    tf!("Change {} · {}", "变更 {} · {}", file.path, file.status),
                ));
            }
        }
    }

    fn search(&self, ws: &Workspace, query: &str) -> Rc<[Row]> {
        if query.is_empty() {
            return categories(ws);
        }
        let query = Query::parse(query);
        let Query {
            provider,
            category,
            term,
        } = query;
        let mut results: Vec<_> = Self::model_results(ws, category, provider, term)
            .into_iter()
            .map(|(score, item)| (score, Row::Ready(item)))
            .collect();
        if provider.is_none() {
            for entry in self.entries.iter().chain(self.memories.iter().flatten()) {
                if category.is_some_and(|c| c.en != entry.category.en) {
                    continue;
                }
                let search = format!(
                    "{} {} {} {}",
                    entry.category.en, entry.category.zh, entry.label, entry.detail
                );
                if let Some(score) = composer::match_score(term, &entry.label, &search) {
                    results.push((score, Row::Ready(entry.item())));
                }
            }
            if query.includes(MESSAGE) {
                Self::add_messages(ws, term, &mut results);
            }
            if query.includes(FILE) && ws.chats.file_index_dir == ws.view.work_dir {
                for file in &ws.chats.file_index {
                    let Some(score) = composer::match_score(term, &file.name, &file.path) else {
                        continue;
                    };
                    let mut path = file.path.clone();
                    if file.is_dir {
                        path.push('/');
                    }
                    let mut item = Reference::new(FILE, &file.name, file.path.clone(), path).item();
                    if file.is_dir {
                        item.icon = IconName::Folder;
                        item.badge = Some(t("Directory", "目录"));
                    }
                    results.push((score, Row::Ready(item)));
                }
            }
        }
        results.sort_by_key(|(score, _)| *score);
        results.into_iter().map(|(_, item)| item).collect()
    }

    fn model_results(
        ws: &Workspace,
        category: Option<&Category>,
        provider: Option<Agent>,
        term: &str,
    ) -> Vec<(u32, PopupItem)> {
        let mut results = Vec::new();
        if category.is_some_and(|c| c.en != AGENT.en && c.en != MODEL.en) {
            return results;
        }
        for agent in Agent::ALL {
            if provider.is_some_and(|a| agent != a) {
                continue;
            }
            let name = agent.name();
            let key = settings::provider_config_key(agent);
            if provider.is_none()
                && category.is_none_or(|c| c.en == AGENT.en)
                && let Some(score) =
                    composer::match_score(term, name, &format!("agent 智能体 {name}"))
            {
                results.push((
                    score,
                    Reference::new(
                        AGENT,
                        name,
                        tf!(
                            "@{name}: Search models for this agent",
                            "@{name}: 搜索此智能体的模型"
                        ),
                        name.into(),
                    )
                    .item(),
                ));
            }
            if category.is_some_and(|c| c.en == AGENT.en) {
                continue;
            }
            let mut seen = HashSet::new();
            let mut model = |label: &str, id: &str| {
                if !id.is_empty() && seen.insert(id.to_owned()) {
                    let score = if id.eq_ignore_ascii_case(term) {
                        0
                    } else if let Some(score) = composer::match_score(
                        term,
                        label,
                        &format!("model 模型 {name} {id} {label}"),
                    ) {
                        score
                    } else {
                        return;
                    };
                    results.push((
                        score,
                        Reference::new(
                            MODEL,
                            label,
                            format!("{name} · {id}"),
                            format!("{name} / {label} · model={id}"),
                        )
                        .item(),
                    ));
                }
            };
            if let Some(models) = ws.ui_state.known_models.get(key) {
                for choice in models {
                    model(&choice.name, &choice.value);
                }
            }
            for session in ws.view.library.sessions().filter(|s| s.agent == agent) {
                if let Some(models) = ws
                    .chats
                    .tasks
                    .get(&session.slug)
                    .and_then(|c| c.models.as_ref())
                {
                    for choice in &models.choices {
                        model(&choice.name, &choice.value.0);
                    }
                    model(&models.current.0, &models.current.0);
                }
            }
            if ws.connection.is_none()
                && let Some(id) = ws.settings.chat_defaults.default_model(agent)
            {
                model(id, id);
            }
            if provider.is_some() && !term.is_empty() && !seen.contains(term) {
                results.push((
                    101,
                    Reference::new(
                        MODEL,
                        &tf!("Reference by ID: {term}", "按 ID 引用 {term}"),
                        tf!(
                            "{name} · Custom ID (unverified)",
                            "{name} · 自填 ID，未验证"
                        ),
                        format!("{name} / {term} · model={term}"),
                    )
                    .item(),
                ));
            } else if category.is_some_and(|c| c.en == MODEL.en) && term.is_empty() {
                results.push((
                    101,
                    PopupItem {
                        label: format!("{name}…"),
                        detail: t("Filter models or enter a model ID", "筛选模型或输入模型 ID")
                            .into(),
                        badge: None,
                        icon: IconName::Search,
                        action: PopupAction::Insert(format!("@{name}:")),
                    },
                ));
            }
        }
        results
    }
}

impl Workspace {
    pub(in crate::ui) fn refresh_references(&mut self) {
        let popup = &self.chats.popup;
        if let (Some(catalog), Some(trigger)) = (&popup.references, &popup.trigger) {
            let matches = catalog.search(self, &trigger.query);
            self.chats.popup.references.as_mut().unwrap().matches = matches;
        }
    }

    pub(super) fn sync_references(&mut self, cx: &mut Context<Self>) {
        let query = &self.chats.popup.trigger.as_ref().unwrap().query;
        if query.is_empty() {
            return;
        }
        let lower = query.to_ascii_lowercase();
        let models =
            query.starts_with("模型") || lower.starts_with("model") || lower.starts_with("codex");
        let query = Query::parse(query);
        let files = query.includes(FILE);
        let memories = query.includes(MEMORY);
        if self.chats.popup.references.is_none() {
            self.chats.popup.references = Some(Catalog::collect(self));
        }
        if self.connection.is_some() {
            self.refresh_references();
            return;
        }
        if files {
            self.ensure_workspace_file_index(cx);
        }
        if memories
            && self
                .chats
                .popup
                .references
                .as_ref()
                .is_some_and(|c| c.memories.is_none() && !c.loading())
        {
            self.load_reference_memories(cx);
        }
        if models
            && let Some(catalog) = self.chats.popup.references.as_mut()
            && !catalog.probed_models
            && !self.ui_state.known_models.contains_key("codex")
        {
            catalog.probed_models = true;
            self.probe_codex_models(cx);
        }
        self.refresh_references();
    }

    fn load_reference_memories(&mut self, cx: &mut Context<Self>) {
        let store = MemoryStore::new(&self.ui_state_dir);
        let mut scopes = vec![(
            t("Global", "全局").to_owned(),
            "global".to_owned(),
            MemoryScope::Global,
        )];
        for project in self.view.library.projects.iter().filter(|p| !p.scratch) {
            let key = project.memory_key();
            scopes.push((
                project.name(),
                format!("project:{key}"),
                MemoryScope::Project(key),
            ));
        }
        for bot in &self.view.library.global_bots {
            scopes.push((
                bot.name.clone(),
                bot.id.to_string(),
                MemoryScope::Bot(bot.id),
            ));
        }
        let task = cx.spawn(async move |this, cx| {
            let memories = cx
                .background_executor()
                .spawn(async move {
                    let mut entries = Vec::new();
                    for (name, target, scope) in scopes {
                        let Ok(doc) = store.load(&scope) else {
                            continue;
                        };
                        for entry in doc.entries {
                            let quote = excerpt(&entry.content, 240);
                            entries.push(Reference::new(
                                MEMORY,
                                &quote,
                                format!("{name} · #{} · {target}", entry.index),
                                format!("{quote} · {name} · target={target} #{}", entry.index),
                            ));
                        }
                    }
                    entries
                })
                .await;
            let _ = this.update(cx, |ws, cx| {
                if let Some(catalog) = &mut ws.chats.popup.references {
                    catalog.memories = Some(memories);
                    catalog.memory_task = None;
                    ws.refresh_references();
                    cx.notify();
                }
            });
        });
        self.chats.popup.references.as_mut().unwrap().memory_task = Some(task);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Agent, Checkout, Phase, SessionLaunch, Store, Workspace, WorkspaceEntry, display, restore,
        settings, state_store,
    };
    use gpui::Focusable;

    #[gpui::test]
    fn reference_picker_searches_across_workspaces_and_restores_tokens(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.add_with_name(root.path(), None).unwrap();
        store
            .create_workspace(1, "移动端".into(), Checkout::Project)
            .unwrap();
        let area = store.library.workspace().unwrap().id.clone();
        for index in 0..16 {
            store
                .create_session(
                    &area,
                    format!("chat-remote-{index}"),
                    "复核".into(),
                    Agent::CodeBuddyChat,
                    SessionLaunch::Background,
                )
                .unwrap();
        }
        store.archive("chat-remote-0", true).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.view.library = store.library;
            ws.chats.tasks.entry(slug.clone()).or_default().core.phase = Phase::Idle;
            for agent in Agent::ALL {
                ws.ui_state.set_known_models(
                    settings::provider_config_key(agent),
                    vec![state_store::CachedModelChoice {
                        value: "auto/example".into(),
                        name: "测试模型".into(),
                        supports_fast: None,
                    }],
                );
            }
            ws.chats.file_index.push(WorkspaceEntry {
                name: "test file.rs".into(),
                path: "src/test file.rs".into(),
                is_dir: false,
            });
            ws.chats.input.focus_handle(cx).focus(w, cx);
            ws
        });
        let input = workspace.read_with(cx, |ws, _| ws.chats.input.clone());
        cx.simulate_input("请看@");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| assert!(!ws.chats.popup.is_open()));
        cx.simulate_keystrokes("backspace");
        cx.simulate_input(" @");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.chats.popup.is_open());
            assert!(ws.chats.popup.references.is_none());
        });
        cx.simulate_keystrokes("tab");
        cx.simulate_input("复核");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            let items = ws.composer_popup_items(cx);
            let catalog = ws.chats.popup.references.as_ref().unwrap();
            assert!(!catalog.loading() && catalog.memories.is_none());
            assert_eq!(items.len(), 16);
            let last = &items[15].resolve(ws).unwrap().detail;
            assert!(
                last.contains("移动端") && last.contains("Side chat") && last.contains("Archived")
            );
        });
        cx.simulate_keystrokes("up tab");
        cx.simulate_input("@auto/example");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            let items = ws.composer_popup_items(cx);
            assert_eq!(items.len(), Agent::ALL.len());
            assert!(
                items
                    .iter()
                    .all(|item| item.resolve(ws).unwrap().badge == Some("Model"))
            );
        });
        cx.simulate_keystrokes("down enter");
        cx.simulate_input("@OpenCode:custom/alpha");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("@文件:test");
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let text = input.read_with(cx, |input, _| {
            assert_eq!(input.tokens().len(), 4);
            assert_eq!(input.cursor(), input.value().len());
            input.value().to_string()
        });
        assert!(text.contains("session_id=chat-remote-0"));
        assert!(text.contains("Codex / 测试模型 · model=auto/example"));
        assert!(text.contains("OpenCode / custom/alpha · model=custom/alpha"));
        assert!(text.ends_with("@File「src/test file.rs」 "));
        assert!(!display(&text).contains("session_id="));
        workspace.read_with(cx, |ws, _| assert_eq!(ws.ui_state.drafts[&slug], text));
        cx.update(|w, cx| input.update(cx, |input, cx| restore(input, &text, w, cx)));
        cx.simulate_keystrokes("backspace");
        input.read_with(cx, |input, _| {
            assert_eq!(input.tokens().len(), 3);
            assert!(!input.value().contains("test file.rs"));
        });
        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(input.read_with(cx, |input, _| input.value()), text);
        cx.simulate_input("#test");
        cx.simulate_keystrokes("tab");
        assert_eq!(input.read_with(cx, |input, _| input.tokens().len()), 4);
        workspace.update(cx, |ws, _| {
            let chat = ws.chats.tasks.entry("chat-remote-1".into()).or_default();
            chat.message(
                super::RoleInChat::Agent,
                None,
                format!("{}验收结果 [Test]", "长消息".repeat(200)),
            );
            chat.message(super::RoleInChat::Thought, None, "验收结果私有推理".into());
        });
        cx.simulate_input("@消息:验收结果");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            let items = ws.composer_popup_items(cx);
            assert_eq!(items.len(), 1);
            let item = items[0].resolve(ws).unwrap();
            assert!(item.label.ends_with("验收结果 [Test]"));
            assert!(item.detail.contains("chat-remote-1"));
        });
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("@消息:[test]");
        cx.run_until_parked();
        let items = workspace.read_with(cx, |ws, cx| ws.composer_popup_items(cx));
        assert_eq!(items.len(), 1);
        workspace.update(cx, |ws, _| {
            assert!(items[0].resolve(ws).unwrap().label.ends_with("[Test]"));
            ws.chats.tasks.remove("chat-remote-1");
            assert!(items[0].resolve(ws).is_none());
        });
    }

    #[gpui::test]
    fn reference_picker_searches_terminals_and_restores_tokens(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.add_with_name(root.path(), None).unwrap();
        store
            .create_workspace(1, "主工作区".into(), Checkout::Project)
            .unwrap();
        let ws_dir = store
            .library
            .workspace()
            .unwrap()
            .directory(&store.library.projects[1])
            .to_path_buf();
        let ws_id = store.library.workspace().unwrap().id.clone();
        store.new_session(1, 0, Agent::CodexChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();

        let dev_worker = uuid::Uuid::new_v4();
        let idle_worker = uuid::Uuid::new_v4();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.view.library = store.library;
            ws.view.work_dir = Some(ws_dir.clone());
            ws.chats.tasks.entry(slug.clone()).or_default().core.phase = Phase::Idle;
            let mut group = crate::ui::terminal_pane::TerminalGroup::default();
            group.tabs = vec![
                crate::ui::terminal_pane::TerminalTab {
                    id: uuid::Uuid::new_v4(),
                    title: "dev-server".into(),
                    script_id: None,
                    last_script_dispatched: None,
                    session: crate::stream::Session::mock_for_test(
                        dev_worker,
                        "PowerShell 7",
                        crate::stream::Update {
                            screen: None,
                            status: crate::stream::Status::Running,
                            busy: true,
                            ..Default::default()
                        },
                    ),
                },
                crate::ui::terminal_pane::TerminalTab {
                    id: uuid::Uuid::new_v4(),
                    title: "PowerShell 7".into(),
                    script_id: None,
                    last_script_dispatched: None,
                    session: crate::stream::Session::mock_for_test(
                        idle_worker,
                        "PowerShell 7",
                        crate::stream::Update {
                            screen: None,
                            status: crate::stream::Status::Running,
                            busy: false,
                            ..Default::default()
                        },
                    ),
                },
            ];
            group.active = 0;
            ws.terminals.insert(ws_dir.clone(), group);
            ws.chats.input.focus_handle(cx).focus(w, cx);
            ws
        });

        let input = workspace.read_with(cx, |ws, _| ws.chats.input.clone());
        cx.simulate_input("@");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            let items = ws.composer_popup_items(cx);
            assert!(
                items
                    .iter()
                    .any(|item| item.resolve(ws).is_some_and(|i| i.label == "Terminal"))
            );
        });

        cx.simulate_input("终端:");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            let items = ws.composer_popup_items(cx);
            assert_eq!(items.len(), 2);
            let first = items[0].resolve(ws).unwrap();
            assert_eq!(first.badge, Some("Terminal"));
            assert_eq!(first.label, "dev-server");
            assert!(first.detail.contains("Current · Running"));
            assert!(first.detail.contains(&dev_worker.to_string()));
            let second = items[1].resolve(ws).unwrap();
            assert!(second.detail.contains("Idle"));
            assert!(second.detail.contains(&idle_worker.to_string()));
        });

        // 按终端 ID 搜索并插入 token
        cx.simulate_input(&dev_worker.to_string());
        cx.run_until_parked();
        workspace.read_with(cx, |ws, cx| {
            let items = ws.composer_popup_items(cx);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].resolve(ws).unwrap().label, "dev-server");
        });
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();

        let text = input.read_with(cx, |input, _| {
            assert_eq!(input.tokens().len(), 1);
            input.value().to_string()
        });
        assert!(text.starts_with("@Terminal「dev-server · "));
        assert!(text.contains(&format!("workspace_id={ws_id}")));
        assert!(text.contains(&format!("terminal_id={dev_worker}")));
        assert!(!display(&text).contains("workspace_id="));
        assert!(!display(&text).contains("terminal_id="));

        cx.update(|w, cx| input.update(cx, |input, cx| restore(input, &text, w, cx)));
        input.read_with(cx, |input, _| {
            assert_eq!(input.tokens().len(), 1);
            assert_eq!(input.value(), text);
        });
    }
}
