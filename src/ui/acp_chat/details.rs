use super::{attachments::DraftKind, *};
use crate::acp::{ContextUsage, TokenBreakdown};
use gpui::{
    ClipboardItem,
    assets::IconName as Asset,
    base::{Tab as BaseTab, Tabs as BaseTabs},
    component::{
        clipboard::Clipboard,
        popover::Popover,
        progress::Progress,
        text::{TextView, TextViewStyle},
    },
};
use std::{
    collections::HashSet,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
};

const INSTRUCTION_CANDIDATES: &[&str] = &[
    "AGENTS.md",
    "CLAUDE.md",
    "GEMINI.md",
    ".cursorrules",
    ".github/copilot-instructions.md",
    ".codex/instructions.md",
];

const PREVIEW_TOUCHED_FILES: usize = 6;
const PREVIEW_GIT_CHANGES: usize = 6;
const PREVIEW_COMMANDS: usize = 5;
const PREVIEW_HOST_PROMPT_LINES: usize = 5;
const PREVIEW_HOST_PROMPT_CHARS: usize = 320;
const MAX_PROMPT_PREVIEW_CHARS: usize = 4_000;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum DetailsSection {
    TouchedFiles,
    GitChanges,
    Commands,
    HostPrompt,
    ForkContext,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DetailsTab {
    #[default]
    Overview,
    Context,
    Prompts,
}

impl DetailsTab {
    const ALL: [Self; 3] = [Self::Overview, Self::Context, Self::Prompts];

    fn label(self) -> &'static str {
        match self {
            Self::Overview => t("Overview", "概览"),
            Self::Context => t("Context", "上下文"),
            Self::Prompts => t("Prompts", "提示词"),
        }
    }
}

#[derive(Default)]
struct TranscriptStats {
    user_messages: usize,
    agent_messages: usize,
    thought_blocks: usize,
    tool_total: usize,
    tool_running: usize,
    tool_failed: usize,
    image_attachments: usize,
    user_chars: usize,
    agent_chars: usize,
    thought_chars: usize,
    total_elapsed: Duration,
    prompts: Vec<PromptRecord>,
    touched_files: Vec<String>,
}

struct PromptRecord {
    index: usize,
    text: String,
    ended_at: Option<chrono::DateTime<chrono::Local>>,
    steer: Option<SteerStatus>,
    images: usize,
}

impl TranscriptStats {
    fn from_chat(chat: Option<&Chat>) -> Self {
        let Some(chat) = chat else {
            return Self::default();
        };
        let mut stats = Self::default();
        for entry in &chat.entries {
            match entry {
                Entry::Message(RoleInChat::User, _, text, details) => {
                    stats.user_messages += 1;
                    stats.user_chars += text.chars().count();
                    let images = details.as_ref().map_or(0, |d| d.images.len());
                    stats.image_attachments += images;
                    stats.prompts.push(PromptRecord {
                        index: stats.user_messages,
                        text: text.clone(),
                        ended_at: details.as_ref().and_then(|d| d.ended_at),
                        steer: details.as_ref().and_then(|d| d.steer),
                        images,
                    });
                }
                Entry::Message(RoleInChat::Agent, _, text, details) => {
                    stats.agent_messages += 1;
                    stats.agent_chars += text.chars().count();
                    if let Some(elapsed) = details.as_ref().and_then(|d| d.elapsed) {
                        stats.total_elapsed += elapsed;
                    }
                }
                Entry::Message(RoleInChat::Thought, _, text, _) => {
                    stats.thought_blocks += 1;
                    stats.thought_chars += text.chars().count();
                }
                Entry::Thought { text, .. } => {
                    stats.thought_blocks += 1;
                    stats.thought_chars += text.chars().count();
                }
                Entry::Tools { .. } => {}
            }
        }
        let mut seen = HashSet::new();
        for tool in chat.tools.values() {
            stats.tool_total += 1;
            match tool.status {
                ToolCallStatus::Pending | ToolCallStatus::InProgress => stats.tool_running += 1,
                ToolCallStatus::Failed => stats.tool_failed += 1,
                _ => {}
            }
            for path in tool.paths() {
                let normalized = normalize_tool_path(&path);
                if normalized.as_os_str().is_empty() {
                    continue;
                }
                let text = normalized.to_string_lossy().replace('\\', "/");
                let key = text.to_ascii_lowercase();
                if seen.insert(key) {
                    stats.touched_files.push(text);
                }
            }
        }
        stats.touched_files.sort();
        stats
    }

    fn total_chars(&self, injected_chars: usize) -> usize {
        self.user_chars + self.agent_chars + self.thought_chars + injected_chars
    }
}

fn session_history_is_loaded(task: &Conversation, chat: Option<&Chat>) -> bool {
    task.acp.is_none()
        || chat.is_some_and(|chat| {
            !chat.core.phase.is_opening()
                && (!chat.entries.is_empty()
                    || (chat.core.phase != Phase::Offline
                        && chat.restore != Some(acp::Restore::Resume)))
        })
}

fn format_tokens(count: u64) -> String {
    if count >= 10_000_000_000 {
        format!("{:.1}B", count as f64 / 1_000_000_000.0)
    } else if count >= 1_000_000_000 {
        format!("{:.2}B", count as f64 / 1_000_000_000.0)
    } else if count >= 10_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000_000 {
        format!("{:.2}M", count as f64 / 1_000_000.0)
    } else if count >= 10_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else if count >= 1_000 {
        format!("{:.2}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

fn format_tokens_exact(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn estimate_tokens_from_text(text: &str) -> u64 {
    let mut cjk = 0u64;
    let mut other = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            other += 1;
        } else {
            cjk += 1;
        }
    }
    // Rough heuristic: ~1 token per 4 ASCII chars, ~0.7 token per CJK/non-ASCII char.
    (other.div_ceil(4) + (cjk * 7).div_ceil(10)).max(u64::from(!text.trim().is_empty()))
}

fn estimate_tokens_from_chars(chars: usize) -> u64 {
    if chars == 0 {
        return 0;
    }
    (chars as u64).div_ceil(3)
}

fn format_elapsed_short(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs == 0 {
        let ms = elapsed.as_millis();
        if ms == 0 {
            "—".into()
        } else {
            format!("{ms}ms")
        }
    } else if secs < 60 {
        format!("{secs}s")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        if mins < 60 {
            format!("{mins}m {rem}s")
        } else {
            let hours = mins / 60;
            let rem_mins = mins % 60;
            format!("{hours}h {rem_mins}m")
        }
    }
}

fn format_cost(amount: f64, currency: Option<&str>) -> String {
    match currency {
        Some("USD") | Some("usd") | None => format!("${amount:.4}"),
        Some(code) => format!("{amount:.4} {code}"),
    }
}

fn format_time(time: chrono::DateTime<chrono::Local>) -> String {
    let today = chrono::Local::now().date_naive();
    if time.date_naive() == today {
        time.format("%H:%M:%S").to_string()
    } else {
        time.format("%m/%d %H:%M").to_string()
    }
}

fn markdown_filename(title: &str, slug: &str) -> String {
    let sanitized: String = title
        .chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let name = sanitized.trim_matches(|ch: char| ch == '.' || ch.is_whitespace());
    if name.is_empty() {
        return format!("{slug}.md");
    }

    let stem = name.split_once('.').map_or(name, |(stem, _)| stem);
    let stem = stem.trim_end().to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(suffix.as_bytes(), [b'1'..=b'9']) || matches!(suffix, "¹" | "²" | "³")
        });
    if reserved {
        format!("_{name}.md")
    } else {
        format!("{name}.md")
    }
}

fn phase_label(phase: &Phase) -> &'static str {
    match phase {
        Phase::Offline => t("Offline", "离线"),
        Phase::Connecting => t("Connecting", "连接中"),
        Phase::LoadingConfig => t("Loading config", "加载配置中"),
        Phase::Saving => t("Saving session", "保存会话中"),
        Phase::RestoringMode => t("Restoring permission mode", "恢复权限模式中"),
        Phase::SwitchingMode => t("Switching permission mode", "切换权限模式中"),
        Phase::SwitchingModel => t("Switching model", "切换模型中"),
        Phase::Idle => t("Ready", "就绪"),
        Phase::Prompting => t("Generating", "生成中"),
        Phase::Cancelling => t("Cancelling", "取消中"),
    }
}

fn restore_label(restore: Option<acp::Restore>, has_saved: bool) -> &'static str {
    match restore {
        Some(acp::Restore::Load) => t("Load full history (load)", "加载完整历史 (load)"),
        Some(acp::Restore::Resume) => t("Resume remote thread (resume)", "恢复远端线程 (resume)"),
        Some(acp::Restore::Unavailable) => t(
            "Current connection only (no restore)",
            "仅当前连接（不支持恢复）",
        ),
        None if has_saved => t("Persisted (pending restore)", "已持久化（待恢复）"),
        None => t("New session", "新会话"),
    }
}

fn selected_choice_label(config: Option<&Arc<SelectConfig>>) -> Option<(String, Option<String>)> {
    let config = config?;
    let current = config.current.0.as_ref();
    let choice = config
        .choices
        .iter()
        .find(|choice| choice.value == config.current);
    let name = choice
        .map(|choice| choice.name.clone())
        .unwrap_or_else(|| current.to_owned());
    let detail = choice
        .and_then(|choice| choice.description.clone())
        .or_else(|| (name != current).then(|| current.to_owned()));
    Some((name, detail))
}

fn usage_bar_color(ratio_pct: f32, surfaces: &Surfaces, cx: &App) -> Hsla {
    if ratio_pct >= 90.0 {
        surfaces.negative
    } else if ratio_pct >= 75.0 {
        surfaces.warning
    } else {
        cx.theme().ring
    }
}

fn usage_percent(usage: &ContextUsage) -> Option<(f32, u64, u64)> {
    let used = usage.context_used?;
    let size = usage.context_size.filter(|&size| size > 0)?;
    let pct = ((used as f64 / size as f64) * 100.0).clamp(0.0, 100.0) as f32;
    Some((pct, used, size))
}

fn truncate_preview(text: &str, max_chars: usize) -> (String, bool) {
    let count = text.chars().count();
    if count <= max_chars {
        (text.to_owned(), false)
    } else {
        let truncated: String = text.chars().take(max_chars).collect();
        (
            tf!(
                "{truncated}\n… (truncated; click Copy for full content)",
                "{truncated}\n…（已截断，完整内容请点复制）"
            ),
            true,
        )
    }
}

fn preview_lines(text: &str, max_lines: usize, max_chars: usize) -> (String, bool) {
    let lines: Vec<&str> = text.lines().collect();
    let over_lines = lines.len() > max_lines;
    let joined = if over_lines {
        lines[..max_lines].join("\n")
    } else {
        text.to_owned()
    };
    if joined.chars().count() > max_chars {
        let clipped: String = joined.chars().take(max_chars).collect();
        (format!("{clipped}…"), true)
    } else if over_lines {
        (format!("{joined}\n…"), true)
    } else {
        (joined, false)
    }
}

fn normalize_tool_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
        && let Ok(url) = url::Url::parse(trimmed)
        && let Ok(path) = url.to_file_path()
    {
        return dunce::simplified(&path).to_path_buf();
    }
    let decoded = percent_encoding::percent_decode_str(trimmed)
        .decode_utf8()
        .ok();
    let text = decoded.as_deref().unwrap_or(trimmed);
    let stripped = text
        .strip_prefix('/')
        .or_else(|| text.strip_prefix('\\'))
        .filter(|rest| {
            matches!(
                rest.as_bytes(),
                [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic()
            )
        })
        .unwrap_or(text);
    #[cfg(windows)]
    let normalized = PathBuf::from(stripped.replace('/', "\\"));
    #[cfg(not(windows))]
    let normalized = PathBuf::from(stripped);
    dunce::simplified(&normalized).to_path_buf()
}

fn resolve_workspace_file(raw: &str, work_dir: Option<&Path>) -> Option<Arc<Path>> {
    let path = normalize_tool_path(raw);
    if path.as_os_str().is_empty() {
        return None;
    }
    let candidate = if path.is_absolute() {
        path
    } else {
        work_dir?.join(path)
    };
    Some(Arc::from(dunce::simplified(&candidate)))
}

fn display_relative_path(raw: &str, work_dir: Option<&Path>) -> (String, bool) {
    let normalized = normalize_tool_path(raw);
    let normalized_str = normalized.to_string_lossy().replace('\\', "/");
    if let Some(work_dir) = work_dir {
        let base = dunce::simplified(work_dir)
            .to_string_lossy()
            .replace('\\', "/");
        let base_trimmed = base.trim_end_matches('/');
        if normalized_str
            .get(..base_trimmed.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(base_trimmed))
            && normalized_str.as_bytes().get(base_trimmed.len()) == Some(&b'/')
        {
            return (normalized_str[base_trimmed.len() + 1..].to_owned(), true);
        }
    }
    let in_workspace = !normalized.is_absolute();
    (normalized_str, in_workspace)
}

fn scan_instruction_files(dir: &Path) -> Vec<String> {
    INSTRUCTION_CANDIDATES
        .iter()
        .filter(|rel| dir.join(rel).is_file())
        .map(|rel| (*rel).to_owned())
        .collect()
}

fn section_title(
    label: impl Into<SharedString>,
    count: Option<String>,
    surfaces: &Surfaces,
) -> Div {
    let label = label.into();
    row()
        .justify_between()
        .gap_2()
        .child(
            div()
                .id(label.clone())
                .role(Role::Heading)
                .aria_label(label.clone())
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(surfaces.sub)
                .child(label),
        )
        .when_some(count, |d, badge| {
            d.child(div().text_xs().text_color(surfaces.mut_fg).child(badge))
        })
}

fn details_card(surfaces: &Surfaces) -> Div {
    col()
        .w_full()
        .p_3()
        .gap_2()
        .rounded(px(10.))
        .bg(surfaces.card)
        .border_1()
        .border_color(surfaces.line)
}

pub(super) fn copy_icon_button(
    id: impl Into<ElementId>,
    text: String,
    tooltip: &'static str,
) -> Button {
    Button::new(id.into())
        .ghost()
        .xsmall()
        .size(px(22.))
        .flex_shrink_0()
        .rounded(px(6.))
        .icon(Asset::Copy)
        .accessibility_label(tooltip)
        .tooltip(tooltip)
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        })
}

fn kv_row(
    id: impl Into<SharedString>,
    label: &'static str,
    value: String,
    mono: bool,
    copy_value: Option<String>,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let id = id.into();
    row()
        .w_full()
        .min_w_0()
        .justify_between()
        .gap_3()
        .text_xs()
        .child(
            div()
                .flex_shrink_0()
                .text_color(surfaces.mut_fg)
                .child(label),
        )
        .child(
            row()
                .flex_1()
                .min_w_0()
                .justify_end()
                .gap_1()
                .child({
                    let tip = value.clone();
                    div()
                        .id(SharedString::from(format!("details-kv-{id}")))
                        .min_w_0()
                        .truncate()
                        .text_color(surfaces.soft)
                        .when(mono, |d| d.font_family(cx.theme().mono_font_family.clone()))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(value)
                })
                .when_some(copy_value, |d, copy| {
                    d.child(copy_icon_button(
                        SharedString::from(format!("details-copy-{id}")),
                        copy,
                        t("Copy", "复制"),
                    ))
                }),
        )
}

fn metric_chip(
    id: impl Into<SharedString>,
    label: &'static str,
    value: String,
    tooltip: Option<String>,
    surfaces: &Surfaces,
    cx: &App,
) -> Stateful<Div> {
    let tip = tooltip.unwrap_or_else(|| tf!("{label}: {value}", "{label}：{value}"));
    let chip_id = SharedString::from(format!("details-metric-{}", id.into()));
    let debug_id = chip_id.clone();
    col()
        .id(chip_id)
        .debug_selector(move || debug_id.to_string())
        .flex_1()
        .min_w(px(74.))
        .px_1p5()
        .py_1p5()
        .gap_0p5()
        .rounded(px(8.))
        .bg(surfaces.inset)
        .border_1()
        .border_color(surfaces.line)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(
            div()
                .text_size(px(11.))
                .text_color(surfaces.mut_fg)
                .truncate()
                .child(label),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(cx.theme().foreground)
                .truncate()
                .child(value),
        )
}

fn token_metric_chip(
    id: impl Into<SharedString>,
    label: &'static str,
    count: u64,
    surfaces: &Surfaces,
    cx: &App,
) -> Stateful<Div> {
    let compact = format_tokens(count);
    let exact = format_tokens_exact(count);
    let tip = if count >= 1_000 {
        tf!(
            "{label}: {compact} ({exact} tokens)",
            "{label}：{compact}（{exact} tokens）"
        )
    } else {
        tf!("{label}: {exact} tokens", "{label}：{exact} tokens")
    };
    metric_chip(id, label, compact, Some(tip), surfaces, cx)
}

fn token_breakdown_grid(
    scope: &'static str,
    title: &'static str,
    breakdown: &TokenBreakdown,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let cache_rate = (breakdown.input > 0 && breakdown.cached_input > 0).then(|| {
        let rate = (breakdown.cached_input as f64 / breakdown.input as f64 * 100.0).min(100.0);
        tf!("Cache hit {rate:.0}%", "缓存命中 {rate:.0}%")
    });
    col()
        .gap_1p5()
        .child(section_title(title, cache_rate, surfaces))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gap_1p5()
                .child(token_metric_chip(
                    format!("{scope}-total"),
                    t("Total", "总计"),
                    breakdown.total,
                    surfaces,
                    cx,
                ))
                .child(token_metric_chip(
                    format!("{scope}-input"),
                    t("Input", "输入"),
                    breakdown.input,
                    surfaces,
                    cx,
                ))
                .child(token_metric_chip(
                    format!("{scope}-cache-read"),
                    t("Cache read", "缓存读"),
                    breakdown.cached_input,
                    surfaces,
                    cx,
                ))
                .when(breakdown.cache_write > 0, |d| {
                    d.child(token_metric_chip(
                        format!("{scope}-cache-write"),
                        t("Cache write", "缓存写"),
                        breakdown.cache_write,
                        surfaces,
                        cx,
                    ))
                })
                .child(token_metric_chip(
                    format!("{scope}-output"),
                    t("Output", "输出"),
                    breakdown.output,
                    surfaces,
                    cx,
                ))
                .when(breakdown.reasoning > 0, |d| {
                    d.child(token_metric_chip(
                        format!("{scope}-reasoning"),
                        t("Reasoning", "思考"),
                        breakdown.reasoning,
                        surfaces,
                        cx,
                    ))
                }),
        )
}

impl Workspace {
    pub(super) fn refresh_instruction_files(&mut self, cx: &mut Context<Self>) {
        let dir = self.view.work_dir.clone();
        self.chats.instruction_files_dir = dir.clone();
        self.chats.instruction_files = dir
            .as_deref()
            .map(scan_instruction_files)
            .unwrap_or_default();
        cx.notify();
    }

    pub(in crate::ui) fn session_details_button(
        &self,
        task: &Conversation,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let slug = task.slug.clone();
        let chat = self.chats.tasks.get(&task.slug);
        let usage_pct = chat.and_then(|chat| usage_percent(&chat.usage));
        let compact_pending = chat.is_some_and(|chat| chat.usage.pending_compact_refresh);
        let tooltip = match usage_pct {
            Some((pct, used, size)) => tf!(
                "Session details · Context {pct:.0}% ({} / {})",
                "会话详情 · 上下文 {pct:.0}% ({} / {})",
                format_tokens(used),
                format_tokens(size),
            ),
            None if compact_pending => t(
                "Session details · Context compacted; updates after next message",
                "会话详情 · 上下文已压缩，发送下条消息后更新占用",
            )
            .to_owned(),
            None => t(
                "Session details · Context, config & prompts",
                "会话详情 · 上下文、配置与提示词",
            )
            .to_owned(),
        };
        let icon_color = usage_pct.and_then(|(pct, _, _)| {
            if pct >= 90.0 {
                Some(surfaces.negative)
            } else if pct >= 75.0 {
                Some(surfaces.warning)
            } else {
                None
            }
        });
        let trigger_icon = match icon_color {
            Some(color) => Icon::new(Asset::Info).text_color(color),
            None => Icon::new(Asset::Info),
        };
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();
        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);

        Popover::new(SharedString::from(format!("session-details-{slug}")))
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p_0()
            .w(px(464.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .trigger(
                Button::new(SharedString::from(format!("session-details-btn-{slug}")))
                    .ghost()
                    .small()
                    .size(px(30.))
                    .flex_shrink_0()
                    .rounded(px(8.))
                    .icon(trigger_icon)
                    .accessibility_label(t("Session details", "会话详情"))
                    .tooltip(tooltip),
            )
            .on_open_change(move |open, _, cx| {
                if *open {
                    let _ = weak_open.update(cx, |workspace, cx| {
                        workspace.refresh_instruction_files(cx);
                    });
                }
            })
            .content(move |_, window, cx| {
                let Some(workspace) = weak_content.upgrade() else {
                    return div().into_any_element();
                };
                let max_body_h =
                    (f32::from(window.viewport_size().height) - 216.).clamp(160., 520.);
                workspace
                    .read(cx)
                    .render_session_details(&slug, weak_content.clone(), max_body_h, cx)
                    .into_any_element()
            })
    }

    fn resolve_session_context(
        &self,
        slug: &str,
    ) -> Option<(&Conversation, Option<String>, Option<PathBuf>)> {
        if let Some((project, workspace, task)) = self.view.library.session_workspace(slug) {
            let scope = if project.name() == workspace.name {
                workspace.name.clone()
            } else {
                format!("{} / {}", project.name(), workspace.name)
            };
            let dir = if self
                .view
                .library
                .workspace()
                .is_some_and(|active| active.id == workspace.id)
            {
                self.view
                    .work_dir
                    .clone()
                    .or_else(|| Some(workspace.directory(project).to_path_buf()))
            } else {
                Some(workspace.directory(project).to_path_buf())
            };
            return Some((task, Some(scope), dir));
        }
        let task = self
            .view
            .library
            .sessions()
            .find(|session| session.slug == slug)?;
        let dir = self
            .view
            .work_dir
            .clone()
            .or_else(|| task.acp.as_ref().map(|saved| saved.cwd.clone()));
        Some((task, None, dir))
    }

    fn preview_injected_prompt(&self, slug: &str, agent: Agent) -> Option<(String, bool)> {
        if let Some(prompt) = self
            .chats
            .tasks
            .get(slug)
            .and_then(|chat| chat.injected_prompt.as_ref())
        {
            return Some((prompt.clone(), true));
        }
        let mut host = self.chat_host(slug)?;
        host.cli.prepare_extensions().ok()?;
        let memory = host.memory.prompt_section().ok()?;
        let text = match agent {
            Agent::CodexChat => host.cli.instructions(Some(&memory)),
            Agent::AntigravityChat | Agent::OpenCodeChat | Agent::CodeBuddyChat | Agent::PiChat => {
                host.cli.prompt_prefix(&memory)
            }
        };
        Some((text, false))
    }

    fn build_session_summary_markdown(
        task: &Conversation,
        scope: Option<&str>,
        work_dir: Option<&Path>,
        chat: Option<&Chat>,
        injected: Option<&str>,
    ) -> String {
        let stats = session_history_is_loaded(task, chat).then(|| TranscriptStats::from_chat(chat));
        let mut lines = Vec::new();
        lines.push(tf!("# Session Details · {}", "# 会话详情 · {}", task.name));
        lines.push(tf!("- Provider: {}", "- 供应商：{}", task.agent.name()));
        lines.push(tf!(
            "- Local Session ID: `{}`",
            "- 本地会话 ID：`{}`",
            task.slug
        ));
        let saved = task
            .acp
            .as_ref()
            .or_else(|| chat.and_then(|c| c.session.as_ref()));
        if let Some(saved) = saved {
            lines.push(tf!(
                "- Provider Session ID: `{}`",
                "- 供应商会话 ID：`{}`",
                saved.id.0
            ));
        }
        if let Some(scope) = scope {
            lines.push(tf!("- Workspace: {scope}", "- 工作区：{scope}"));
        }
        if let Some(dir) = work_dir {
            lines.push(tf!(
                "- Working Directory: `{}`",
                "- 工作目录：`{}`",
                dir.display()
            ));
            if dir.join(".git").exists()
                && let Ok(branch) = crate::git::branch(dir)
                && !branch.is_empty()
            {
                lines.push(tf!("- Git Branch: `{branch}`", "- Git 分支：`{branch}`"));
            }
        }
        if let Some((model, detail)) = selected_choice_label(chat.and_then(|c| c.models.as_ref())) {
            let suffix = detail.map_or(String::new(), |d| format!(" ({d})"));
            lines.push(tf!("- Model: {model}{suffix}", "- 模型：{model}{suffix}"));
        }
        if let Some((thought, _)) = selected_choice_label(chat.and_then(|c| c.thoughts.as_ref())) {
            lines.push(tf!("- Thinking Effort: {thought}", "- 思考深度：{thought}"));
        }
        if let Some((mode, _)) = selected_choice_label(chat.and_then(|c| c.modes.as_ref())) {
            lines.push(tf!("- Permission Mode: {mode}", "- 权限模式：{mode}"));
        }
        if stats.is_some()
            && let Some(usage) = chat.map(|c| &c.usage)
        {
            if let Some((pct, used, size)) = usage_percent(usage) {
                lines.push(tf!(
                    "- Context Window: {used} / {size} tokens ({pct:.1}%)",
                    "- 上下文窗口：{used} / {size} tokens ({pct:.1}%)"
                ));
            } else if usage.pending_compact_refresh {
                let limit =
                    usage
                        .context_size
                        .filter(|&size| size > 0)
                        .map_or(String::new(), |size| {
                            tf!(
                                " (window limit {size} tokens)",
                                "（窗口上限 {size} tokens）"
                            )
                        });
                lines.push(tf!(
                    "- Context Window: compacted, pending next message refresh{limit}",
                    "- 上下文窗口：已压缩，等待下轮消息刷新{limit}"
                ));
            }
            if let Some(total) = &usage.total {
                lines.push(tf!(
                    "- Cumulative Tokens: total {} (input {} / cached {} / output {} / reasoning {})",
                    "- 累计 Token：总计 {}（输入 {} / 缓存 {} / 输出 {} / 思考 {}）",
                    total.total,
                    total.input,
                    total.cached_input,
                    total.output,
                    total.reasoning
                ));
            }
        }
        if let Some(stats) = &stats {
            let label = if chat.is_some_and(|chat| chat.restore == Some(acp::Restore::Resume)) {
                t(
                    "Conversation Stats (local record)",
                    "对话统计（当前本地记录）",
                )
            } else {
                t("Conversation Stats", "对话统计")
            };
            lines.push(tf!(
                "- {label}: {} prompts · {} replies · {} tool calls · elapsed {}",
                "- {label}：{} 条提问 · {} 条回复 · {} 次工具调用 · 耗时 {}",
                stats.user_messages,
                stats.agent_messages,
                stats.tool_total,
                format_elapsed_short(stats.total_elapsed),
            ));
        } else {
            lines.push(
                t(
                    "- Conversation Stats: session history not loaded",
                    "- 对话统计：会话历史尚未加载",
                )
                .into(),
            );
        }
        if let Some(injected) = injected {
            lines.push(String::new());
            lines.push(t("## Injected Prompt", "## 注入提示词").into());
            lines.push(injected.to_owned());
        }
        if let Some(stats) = stats
            && !stats.prompts.is_empty()
        {
            lines.push(String::new());
            lines.push(t("## User Prompts", "## 用户提示词").into());
            for record in stats.prompts {
                lines.push(format!("### #{}", record.index));
                lines.push(record.text);
            }
        }
        lines.join("\n")
    }

    fn export_chat_markdown(
        &self,
        slug: &str,
    ) -> Result<(String, String, Option<PathBuf>), &'static str> {
        let (task, scope, work_dir) = self
            .resolve_session_context(slug)
            .ok_or_else(|| t("Session to export not found", "找不到要导出的会话"))?;
        let chat = self.chats.tasks.get(&task.slug);
        if !session_history_is_loaded(task, chat) {
            if chat.is_some_and(|chat| chat.core.phase.is_opening()) {
                return Err(t(
                    "Session history is still loading; please try exporting later",
                    "会话历史正在加载，请稍后再导出",
                ));
            }
            if chat.is_some_and(|chat| {
                chat.core.phase != Phase::Offline && chat.restore == Some(acp::Restore::Resume)
            }) {
                return Err(t(
                    "Provider only supports resume; no local session record available to export",
                    "供应商仅支持续接，当前没有可导出的本地会话记录",
                ));
            }
            return Err(t(
                "Session history is not loaded; open the session before exporting",
                "会话历史尚未加载，请先打开会话再导出",
            ));
        }
        let mut lines = Vec::new();
        lines.push(format!("# {}", task.name));
        lines.push(String::new());
        lines.push(tf!("- Provider: {}", "- 供应商：{}", task.agent.name()));
        lines.push(tf!("- Session ID: `{}`", "- 会话 ID：`{}`", task.slug));
        if let Some(scope) = scope {
            lines.push(tf!("- Workspace: {scope}", "- 工作区：{scope}"));
        }
        if let Some(dir) = &work_dir {
            lines.push(tf!(
                "- Working Directory: `{}`",
                "- 工作目录：`{}`",
                dir.display()
            ));
        }
        lines.push(tf!(
            "- Exported At: {}",
            "- 导出时间：{}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        ));
        lines.push(String::new());
        lines.push("---".into());
        lines.push(String::new());
        if let Some(chat) = chat {
            for entry in &chat.entries {
                match entry {
                    Entry::Message(RoleInChat::User, _, text, _) => {
                        lines.push(t("## User", "## 用户").into());
                        lines.push(String::new());
                        lines.push(text.clone());
                        lines.push(String::new());
                    }
                    Entry::Message(RoleInChat::Agent, _, text, _) => {
                        lines.push(format!("## {}", task.agent.name()));
                        lines.push(String::new());
                        lines.push(text.clone());
                        lines.push(String::new());
                    }
                    Entry::Message(RoleInChat::Thought, _, text, _)
                    | Entry::Thought { text, .. } => {
                        if !text.trim().is_empty() {
                            lines.push(
                                t(
                                    "<details><summary>Thinking</summary>",
                                    "<details><summary>思考过程</summary>",
                                )
                                .into(),
                            );
                            lines.push(String::new());
                            lines.push(text.clone());
                            lines.push(String::new());
                            lines.push("</details>".into());
                            lines.push(String::new());
                        }
                    }
                    Entry::Tools { ids } => {
                        for id in ids {
                            if let Some(tool) = chat.tools.get(id) {
                                lines.push(tf!(
                                    "- Tool: `{}`",
                                    "- 工具：`{}`",
                                    transcript::single_line_title(&tool.title)
                                ));
                            }
                        }
                        lines.push(String::new());
                    }
                }
            }
        }
        Ok((
            markdown_filename(&task.name, &task.slug),
            lines.join("\n"),
            work_dir,
        ))
    }

    pub(super) fn export_chat_to_file(
        &mut self,
        slug: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (filename, content, work_dir) = match self.export_chat_markdown(slug) {
            Ok(export) => export,
            Err(error) => {
                self.push_notice(notices::NoticeLevel::Error, error, cx);
                return;
            }
        };
        let default_dir = work_dir
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let receive_path = cx.prompt_for_new_path(&default_dir, Some(&filename));
        cx.spawn_in(window, async move |this, cx| {
            let result = match receive_path.await {
                Ok(Ok(Some(path))) => cx
                    .background_executor()
                    .spawn(async move {
                        let directory = path.parent().unwrap_or_else(|| Path::new("."));
                        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
                        temporary.write_all(content.as_bytes())?;
                        temporary.persist(&path).map_err(|error| error.error)?;
                        Ok(tf!("Exported to {}", "已导出到 {}", path.display()))
                    })
                    .await
                    .map_err(|error: std::io::Error| error.to_string()),
                Ok(Ok(None)) => return,
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err(t("Save dialog returned no result", "保存对话框未返回结果").into()),
            };
            let _ = this.update_in(cx, |workspace, _, cx| {
                let (level, message) = match result {
                    Ok(message) => (notices::NoticeLevel::Success, message),
                    Err(error) => (
                        notices::NoticeLevel::Error,
                        tf!("Export failed ({error})", "导出失败（{error}）"),
                    ),
                };
                workspace.push_notice(level, message, cx);
            });
        })
        .detach();
    }

    pub(in crate::ui) fn copy_session_details(&mut self, slug: &str, cx: &mut Context<Self>) {
        let Some((task, scope, work_dir)) = self.resolve_session_context(slug) else {
            return;
        };
        let chat = self.chats.tasks.get(&task.slug);
        let injected = self.preview_injected_prompt(&task.slug, task.agent);
        let summary_md = Self::build_session_summary_markdown(
            task,
            scope.as_deref(),
            work_dir.as_deref(),
            chat,
            injected.as_ref().map(|(text, _)| text.as_str()),
        );
        cx.write_to_clipboard(ClipboardItem::new_string(summary_md));
        self.push_notice(
            notices::NoticeLevel::Success,
            t("Session details copied", "已复制会话详情"),
            cx,
        );
    }

    fn render_session_details(
        &self,
        slug: &str,
        weak: WeakEntity<Self>,
        max_body_h: f32,
        cx: &App,
    ) -> Div {
        let surfaces = Surfaces::new(cx);
        let Some((task, scope, work_dir)) = self.resolve_session_context(slug) else {
            return col().p_4().child(hint(
                t(
                    "This session is unavailable or archived.",
                    "当前会话不可用或已归档。",
                ),
                cx,
            ));
        };
        let chat = self.chats.tasks.get(&task.slug);
        let queue = self
            .chats
            .queues
            .as_ref()
            .ok()
            .and_then(|q| q.get(&task.slug));
        let status = self.chats.session_status(task);
        let stats = TranscriptStats::from_chat(chat);
        let injected = self.preview_injected_prompt(&task.slug, task.agent);
        let active_tab = self.chats.details_tab;

        let header = col()
            .px_3p5()
            .pt_3()
            .pb_2p5()
            .gap_2p5()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(agent_icon(task.agent, cx).with_size(px(16.)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(t("Session Details", "会话详情")),
                            )
                            .child({
                                let name = task.name.clone();
                                div()
                                    .id(SharedString::from(format!(
                                        "details-header-name-{}",
                                        task.slug
                                    )))
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(surfaces.mut_fg)
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(name.clone()).build(window, cx)
                                    })
                                    .child(task.name.clone())
                            }),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .gap_1()
                            .rounded_full()
                            .bg(surfaces.over)
                            .border_1()
                            .border_color(surfaces.line)
                            .text_size(px(11.))
                            .text_color(surfaces.soft)
                            .child(navigation::status_icon(status, px(12.), cx))
                            .child(status.label()),
                    ),
            )
            .child(
                BaseTabs::new("session-details-tabs")
                    .flex()
                    .items_center()
                    .w_full()
                    .p_0p5()
                    .gap_1()
                    .rounded(px(9.))
                    .bg(surfaces.inset)
                    .border_1()
                    .border_color(surfaces.line)
                    .children(DetailsTab::ALL.into_iter().enumerate().map(|(index, tab)| {
                        let selected = active_tab == tab;
                        let weak = weak.clone();
                        let label = match tab {
                            DetailsTab::Prompts if !stats.prompts.is_empty() => {
                                format!("{} ({})", tab.label(), stats.prompts.len())
                            }
                            DetailsTab::Context
                                if !stats.touched_files.is_empty()
                                    || !self.chats.instruction_files.is_empty() =>
                            {
                                let count =
                                    stats.touched_files.len() + self.chats.instruction_files.len();
                                format!("{} ({count})", tab.label())
                            }
                            _ => tab.label().to_owned(),
                        };
                        let hover_bg = surfaces.over;
                        let soft_fg = surfaces.soft;
                        BaseTab::new(("session-details-tab", index))
                            .selected(selected)
                            .set_position(index + 1, DetailsTab::ALL.len())
                            .accessibility_label(label.clone())
                            .flex_1()
                            .h(px(26.))
                            .px_2()
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .line_height(relative(1.45))
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.bg(surfaces.tint)
                                    .border_1()
                                    .border_color(surfaces.accent_edge)
                                    .text_color(cx.theme().ring)
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!selected, |d| {
                                d.text_color(surfaces.sub)
                                    .hover(move |s| s.bg(hover_bg).text_color(soft_fg))
                            })
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |workspace, cx| {
                                    workspace.chats.details_tab = tab;
                                    cx.notify();
                                });
                            })
                            .child(label)
                    })),
            );

        let body_content = match active_tab {
            DetailsTab::Overview => self.render_details_overview(
                task,
                scope.as_deref(),
                work_dir.as_deref(),
                chat,
                queue,
                &stats,
                injected.as_ref().map(|(text, _)| text.as_str()),
                &surfaces,
                cx,
            ),
            DetailsTab::Context => self.render_details_context(
                task,
                work_dir.as_deref(),
                chat,
                &stats,
                weak.clone(),
                &surfaces,
                cx,
            ),
            DetailsTab::Prompts => self.render_details_prompts(
                task,
                chat,
                queue,
                &stats,
                injected,
                weak.clone(),
                &surfaces,
                cx,
            ),
        };

        col().w_full().min_w_0().child(header).child(
            scroll_edges::VerticalScroll::new(
                body_content
                    .id(SharedString::from(format!(
                        "session-details-scroll-{}-{}",
                        task.slug,
                        active_tab.label()
                    )))
                    .p_3p5()
                    .gap_3(),
            )
            .scrollbar()
            .max_h(px(max_body_h)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_details_overview(
        &self,
        task: &Conversation,
        scope: Option<&str>,
        work_dir: Option<&Path>,
        chat: Option<&Chat>,
        queue: Option<&VecDeque<QueuedMessage>>,
        stats: &TranscriptStats,
        injected: Option<&str>,
        surfaces: &Surfaces,
        cx: &App,
    ) -> Div {
        let phase = chat.map_or(&Phase::Offline, |c| &c.core.phase);
        let usage = chat.map(|c| &c.usage);
        let saved = task
            .acp
            .as_ref()
            .or_else(|| chat.and_then(|c| c.session.as_ref()));
        let injected_chars = injected.map_or(0, |s| s.chars().count());
        let total_chars = stats.total_chars(injected_chars);

        // 1. Context window & token usage card
        let usage_card = {
            let mut card = details_card(surfaces);
            if let Some(usage) = usage
                && let Some((pct, used, size)) = usage_percent(usage)
            {
                let color = usage_bar_color(pct, surfaces, cx);
                card = card
                    .child(section_title(
                        t("Context Window", "上下文窗口"),
                        Some(format!(
                            "{} / {} ({pct:.1}%)",
                            format_tokens(used),
                            format_tokens(size),
                        )),
                        surfaces,
                    ))
                    .child(
                        Progress::new(SharedString::from(format!(
                            "details-context-progress-{}",
                            task.slug
                        )))
                        .small()
                        .value(pct)
                        .color(color)
                        .accessibility_label(tf!(
                            "Context usage {pct:.1}%",
                            "上下文占用 {pct:.1}%"
                        )),
                    )
                    .child(
                        row()
                            .justify_between()
                            .text_size(px(11.))
                            .text_color(surfaces.mut_fg)
                            .child(tf!(
                                "Used {} tokens · Remaining {}",
                                "已用 {} tokens · 剩余 {}",
                                format_tokens_exact(used),
                                format_tokens(size.saturating_sub(used)),
                            ))
                            .when_some(usage.cost_amount, |d, amount| {
                                d.child(tf!(
                                    "Cost {}",
                                    "费用 {}",
                                    format_cost(amount, usage.cost_currency.as_deref())
                                ))
                            }),
                    );
                if let Some(total) = usage.total.as_ref().or(usage.last.as_ref()) {
                    card = card.child(
                        row()
                            .w_full()
                            .flex_wrap()
                            .gap_1p5()
                            .child(token_metric_chip(
                                "overview-total-input",
                                t("Total input", "累计输入"),
                                total.input,
                                surfaces,
                                cx,
                            ))
                            .child(token_metric_chip(
                                "overview-cache-hits",
                                t("Cache hits", "缓存命中"),
                                total.cached_input,
                                surfaces,
                                cx,
                            ))
                            .child(token_metric_chip(
                                "overview-total-output",
                                t("Total output", "累计输出"),
                                total.output,
                                surfaces,
                                cx,
                            ))
                            .when(total.reasoning > 0, |d| {
                                d.child(token_metric_chip(
                                    "overview-reasoning",
                                    t("Reasoning tokens", "思考 Token"),
                                    total.reasoning,
                                    surfaces,
                                    cx,
                                ))
                            }),
                    );
                }
            } else if let Some(usage) = usage.filter(|u| u.pending_compact_refresh) {
                let subtitle = match usage.context_size.filter(|&size| size > 0) {
                    Some(size) => tf!(
                        "Compacted · Limit {}",
                        "已压缩 · 窗口上限 {}",
                        format_tokens(size)
                    ),
                    None => t("Compacted · Pending refresh", "已压缩 · 待刷新").to_owned(),
                };
                card = card
                    .child(section_title(
                        t("Context Window", "上下文窗口"),
                        Some(subtitle),
                        surfaces,
                    ))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(surfaces.mut_fg)
                            .child(t(
                                "Context has been compacted; previous usage is stale and will refresh after your next message.",
                                "已完成上下文压缩，旧占用已失效；发送下一条消息后将自动刷新压缩后的实际占用。",
                            )),
                    );
                if let Some(amount) = usage.cost_amount {
                    card = card.child(div().text_size(px(11.)).text_color(surfaces.mut_fg).child(
                        tf!(
                            "Cost {}",
                            "费用 {}",
                            format_cost(amount, usage.cost_currency.as_deref())
                        ),
                    ));
                }
                if let Some(total) = usage.total.as_ref() {
                    card = card.child(token_breakdown_grid(
                        "overview-compacted-total",
                        t("Session Cumulative Usage", "会话累计消耗"),
                        total,
                        surfaces,
                        cx,
                    ));
                }
            } else if let Some(breakdown) = usage.and_then(|u| u.total.as_ref().or(u.last.as_ref()))
            {
                card = card.child(token_breakdown_grid(
                    "overview-unreported",
                    t(
                        "Token Usage (window limit unreported)",
                        "Token 用量（未上报窗口上限）",
                    ),
                    breakdown,
                    surfaces,
                    cx,
                ));
            } else {
                let est_tokens = estimate_tokens_from_chars(total_chars);
                card = card
                    .child(section_title(
                        t("Context Window", "上下文窗口"),
                        Some(t("Awaiting runtime report", "等待运行时上报").into()),
                        surfaces,
                    ))
                    .child(
                        row()
                            .w_full()
                            .flex_wrap()
                            .gap_1p5()
                            .child(metric_chip(
                                "overview-est-tokens",
                                t("Local estimate", "本地估算"),
                                format!("~{} tok", format_tokens(est_tokens)),
                                Some(tf!(
                                    "Local estimate: ~{} tokens",
                                    "本地估算：约 {} tokens",
                                    format_tokens_exact(est_tokens)
                                )),
                                surfaces,
                                cx,
                            ))
                            .child(metric_chip(
                                "overview-session-chars",
                                t("Session text", "会话文本"),
                                tf!(
                                    "{} chars",
                                    "{} 字",
                                    format_tokens_exact(total_chars as u64)
                                ),
                                None,
                                surfaces,
                                cx,
                            ))
                            .child(metric_chip(
                                "overview-injected-chars",
                                t("Injected prompt", "注入提示词"),
                                tf!(
                                    "{} chars",
                                    "{} 字",
                                    format_tokens_exact(injected_chars as u64)
                                ),
                                None,
                                surfaces,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(surfaces.mut_fg)
                            .child(t(
                                "Exact context usage and breakdown will appear after the first turn reports token events.",
                                "首轮对话产生 Token 事件后将自动显示精确上下文占用与分布。",
                            )),
                    );
            }
            card
        };

        // 2. Runtime & model configuration
        let model_info = selected_choice_label(chat.and_then(|c| c.models.as_ref()));
        let thought_info = selected_choice_label(chat.and_then(|c| c.thoughts.as_ref()));
        let speed_info = selected_choice_label(chat.and_then(|c| c.speeds.as_ref()));
        let mode_info = selected_choice_label(chat.and_then(|c| c.modes.as_ref())).or_else(|| {
            task.permission_mode
                .as_ref()
                .map(|m| (m.value.0.to_string(), None))
        });

        let runtime_card = details_card(surfaces)
            .child(section_title(
                t("Runtime & Config", "运行时与配置"),
                Some(phase_label(phase).into()),
                surfaces,
            ))
            .child(kv_row(
                "provider",
                t("Provider", "供应商"),
                task.agent.name().to_owned(),
                false,
                None,
                surfaces,
                cx,
            ))
            .child(kv_row(
                "model",
                t("Model", "当前模型"),
                model_info
                    .as_ref()
                    .map(|(name, detail)| match detail {
                        Some(detail) if !detail.is_empty() && detail != name => {
                            format!("{name} · {detail}")
                        }
                        _ => name.clone(),
                    })
                    .unwrap_or_else(|| t("Loads on connect", "连接后加载").into()),
                false,
                model_info.map(|(name, _)| name),
                surfaces,
                cx,
            ))
            .when_some(thought_info, |d, (name, _)| {
                d.child(kv_row(
                    "thought",
                    t("Thinking effort", "思考深度"),
                    name,
                    false,
                    None,
                    surfaces,
                    cx,
                ))
            })
            .when_some(speed_info, |d, (name, _)| {
                d.child(kv_row(
                    "speed",
                    t("Speed", "响应速度"),
                    name,
                    false,
                    None,
                    surfaces,
                    cx,
                ))
            })
            .when_some(mode_info, |d, (name, detail)| {
                let text = match detail {
                    Some(detail) if !detail.is_empty() => format!("{name} ({detail})"),
                    _ => name,
                };
                d.child(kv_row(
                    "mode",
                    t("Permission mode", "权限模式"),
                    text,
                    false,
                    None,
                    surfaces,
                    cx,
                ))
            })
            .child(kv_row(
                "restore",
                t("Restore policy", "恢复策略"),
                restore_label(chat.and_then(|c| c.restore), saved.is_some()).to_owned(),
                false,
                None,
                surfaces,
                cx,
            ))
            .when_some(chat.and_then(|c| c.connected_at), |d, time| {
                d.child(kv_row(
                    "connected",
                    t("Connected", "本次连接"),
                    format_time(time),
                    true,
                    None,
                    surfaces,
                    cx,
                ))
            })
            .when_some(chat.and_then(|c| c.last_activity_at), |d, time| {
                d.child(kv_row(
                    "activity",
                    t("Last activity", "最近活动"),
                    format_time(time),
                    true,
                    None,
                    surfaces,
                    cx,
                ))
            });

        // 3. Session identity & workspace metadata
        let saved_id = saved.map(|s| s.id.0.to_string());
        let dir_text = work_dir.map(|d| d.display().to_string());
        let identity_card = details_card(surfaces)
            .child(section_title(
                t("Identity & Workspace", "标识与工作区"),
                None,
                surfaces,
            ))
            .child(kv_row(
                "slug",
                t("Local ID", "本地 ID"),
                task.slug.clone(),
                true,
                Some(task.slug.clone()),
                surfaces,
                cx,
            ))
            .child(kv_row(
                "provider-id",
                t("Remote thread ID", "远端线程 ID"),
                saved_id
                    .clone()
                    .unwrap_or_else(|| t("Unassigned", "尚未分配").into()),
                true,
                saved_id,
                surfaces,
                cx,
            ))
            .child(kv_row(
                "scope",
                t("Workspace", "所属工作区"),
                scope.unwrap_or(t("Standalone chat", "独立对话")).to_owned(),
                false,
                None,
                surfaces,
                cx,
            ))
            .when_some(dir_text, |d, path| {
                d.child(kv_row(
                    "work-dir",
                    t("Working directory", "工作目录"),
                    path.clone(),
                    true,
                    Some(path),
                    surfaces,
                    cx,
                ))
            })
            .when_some(
                chat.and_then(|c| c.fork_context.as_ref().or(c.pending_fork.as_ref())),
                |d, fork| {
                    d.child(kv_row(
                        "fork-origin",
                        t("Forked from", "分叉来源"),
                        tf!(
                            "{} ({} inherited messages)",
                            "{}（继承 {} 条历史）",
                            fork.origin_name,
                            fork.message_count
                        ),
                        false,
                        None,
                        surfaces,
                        cx,
                    ))
                },
            )
            .when(self.view.is_git && !self.view.branch.is_empty(), |d| {
                let changes = self.view.files.len();
                let value = if changes == 1 {
                    tf!("{} (1 change)", "{}（1 处变更）", self.view.branch)
                } else {
                    tf!(
                        "{} ({changes} changes)",
                        "{}（{changes} 处变更）",
                        self.view.branch
                    )
                };
                d.child(kv_row(
                    "branch",
                    t("Git branch", "Git 分支"),
                    value,
                    true,
                    Some(self.view.branch.clone()),
                    surfaces,
                    cx,
                ))
            });

        // 4. Activity stats
        let pending_approvals = chat.map_or(0, |c| c.core.permissions().len());
        let pending_questions = chat.map_or(0, |c| c.core.questions().len());
        let queued_count = queue.map_or(0, VecDeque::len);
        let tool_value = if stats.tool_failed > 0 {
            tf!(
                "{} ({} failed)",
                "{} ({} 失败)",
                stats.tool_total,
                stats.tool_failed
            )
        } else if stats.tool_running > 0 {
            tf!(
                "{} ({} running)",
                "{} ({} 运行)",
                stats.tool_total,
                stats.tool_running
            )
        } else {
            stats.tool_total.to_string()
        };
        let elapsed_summary = (!stats.total_elapsed.is_zero()).then(|| {
            tf!(
                "Elapsed {}",
                "累计耗时 {}",
                format_elapsed_short(stats.total_elapsed)
            )
        });
        let stats_card = details_card(surfaces)
            .child(section_title(
                t("Activity Stats", "对话活动统计"),
                elapsed_summary,
                surfaces,
            ))
            .child(
                row()
                    .w_full()
                    .flex_wrap()
                    .gap_1p5()
                    .child(metric_chip(
                        "stats-prompts",
                        t("Prompts", "提问"),
                        stats.user_messages.to_string(),
                        None,
                        surfaces,
                        cx,
                    ))
                    .child(metric_chip(
                        "stats-replies",
                        t("Replies", "回复"),
                        stats.agent_messages.to_string(),
                        None,
                        surfaces,
                        cx,
                    ))
                    .child(metric_chip(
                        "stats-thoughts",
                        t("Thoughts", "思考"),
                        stats.thought_blocks.to_string(),
                        None,
                        surfaces,
                        cx,
                    ))
                    .child(metric_chip(
                        "stats-tools",
                        t("Tools", "工具"),
                        tool_value,
                        None,
                        surfaces,
                        cx,
                    )),
            )
            .when(
                pending_approvals > 0
                    || pending_questions > 0
                    || queued_count > 0
                    || chat.and_then(|c| c.error.as_ref()).is_some(),
                |d| {
                    d.child(
                        row()
                            .flex_wrap()
                            .gap_1p5()
                            .when(pending_approvals > 0, |r| {
                                r.child(status_pill(
                                    tf!(
                                        "Pending approvals {pending_approvals}",
                                        "待审批 {pending_approvals}"
                                    ),
                                    surfaces.warning,
                                    surfaces,
                                ))
                            })
                            .when(pending_questions > 0, |r| {
                                r.child(status_pill(
                                    tf!(
                                        "Pending questions {pending_questions}",
                                        "待回答 {pending_questions}"
                                    ),
                                    surfaces.warning,
                                    surfaces,
                                ))
                            })
                            .when(queued_count > 0, |r| {
                                r.child(status_pill(
                                    tf!("Queued {queued_count}", "排队 {queued_count}"),
                                    cx.theme().ring,
                                    surfaces,
                                ))
                            })
                            .when(chat.and_then(|c| c.error.as_ref()).is_some(), |r| {
                                r.child(status_pill(
                                    t("Has errors", "存在错误").into(),
                                    surfaces.negative,
                                    surfaces,
                                ))
                            }),
                    )
                },
            );

        col()
            .child(usage_card)
            .child(runtime_card)
            .child(identity_card)
            .child(stats_card)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_details_context(
        &self,
        task: &Conversation,
        work_dir: Option<&Path>,
        chat: Option<&Chat>,
        stats: &TranscriptStats,
        weak: WeakEntity<Self>,
        surfaces: &Surfaces,
        cx: &App,
    ) -> Div {
        let mut container = col();

        // 1. Detailed token breakdown (last vs total)
        if let Some(usage) = chat.map(|c| &c.usage)
            && (usage.last.is_some() || usage.total.is_some())
        {
            let mut card = details_card(surfaces);
            if let Some(last) = &usage.last {
                card = card.child(token_breakdown_grid(
                    "context-last",
                    t("Last Turn Context", "最近一轮上下文"),
                    last,
                    surfaces,
                    cx,
                ));
            }
            if let Some(total) = &usage.total {
                card = card.child(token_breakdown_grid(
                    "context-total",
                    t("Session Cumulative Usage", "会话累计消耗"),
                    total,
                    surfaces,
                    cx,
                ));
            }
            container = container.child(card);
        }

        // 2. Workspace instruction / rules files
        let instructions_card = {
            let mut card = details_card(surfaces).child(section_title(
                t("Workspace Rules & Instructions", "工作区规则与指令文件"),
                Some(tf!("{}", "{} 个", self.chats.instruction_files.len())),
                surfaces,
            ));
            if self.chats.instruction_files.is_empty() {
                card = card.child(div().text_xs().text_color(surfaces.mut_fg).child(
                    t(
                        "No rule files (AGENTS.md / CLAUDE.md / GEMINI.md, etc.) detected in the working directory.",
                        "未在当前工作目录检测到 AGENTS.md / CLAUDE.md / GEMINI.md 等规则文件。",
                    ),
                ));
            } else {
                for (idx, rel) in self.chats.instruction_files.iter().enumerate() {
                    let target = work_dir.map(|dir| Arc::<Path>::from(dir.join(rel)));
                    card = card.child(clickable_file_row(
                        SharedString::from(format!("details-rule-{idx}-{}", task.slug)),
                        rel.clone(),
                        None,
                        target,
                        weak.clone(),
                        surfaces,
                        cx,
                    ));
                }
            }
            card
        };
        container = container.child(instructions_card);

        // 3. Files touched by tools during this session
        let touched_card = {
            let total = stats.touched_files.len();
            let expanded = self
                .chats
                .details_expanded
                .contains(&DetailsSection::TouchedFiles);
            let mut card = details_card(surfaces).child(section_title(
                t("Files Touched in Session", "本会话涉及的文件"),
                Some(tf!("{total}", "{total} 个")),
                surfaces,
            ));
            if total == 0 {
                card = card.child(div().text_xs().text_color(surfaces.mut_fg).child(t(
                    "No files have been read or modified by tool calls in this session.",
                    "当前会话的工具调用尚未读取或修改文件。",
                )));
            } else {
                let mut rows: Vec<(bool, String, Option<Arc<Path>>)> = stats
                    .touched_files
                    .iter()
                    .map(|raw| {
                        let (display, in_workspace) = display_relative_path(raw, work_dir);
                        let target = resolve_workspace_file(raw, work_dir);
                        (in_workspace, display, target)
                    })
                    .collect();
                rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                let limit = if expanded {
                    rows.len()
                } else {
                    PREVIEW_TOUCHED_FILES
                };
                card =
                    card.child(col().gap_0p5().children(
                        rows.into_iter().take(limit).enumerate().map(
                            |(idx, (_, display, target))| {
                                clickable_file_row(
                                    SharedString::from(format!(
                                        "details-touched-{idx}-{}",
                                        task.slug
                                    )),
                                    display,
                                    None,
                                    target,
                                    weak.clone(),
                                    surfaces,
                                    cx,
                                )
                            },
                        ),
                    ));
                if total > PREVIEW_TOUCHED_FILES {
                    card = card.child(section_expand_button(
                        SharedString::from(format!("details-toggle-touched-{}", task.slug)),
                        expanded,
                        tf!("Show all {total} files", "展开全部 {total} 个文件"),
                        DetailsSection::TouchedFiles,
                        weak.clone(),
                        surfaces,
                    ));
                }
            }
            card
        };
        container = container.child(touched_card);

        // 4. Current Git modified files in workspace
        if self.view.is_git {
            let total = self.view.files.len();
            let expanded = self
                .chats
                .details_expanded
                .contains(&DetailsSection::GitChanges);
            let mut git_card = details_card(surfaces).child(section_title(
                t("Workspace Git Changes", "工作区 Git 变更上下文"),
                Some(tf!("{total}", "{total} 处")),
                surfaces,
            ));
            if total == 0 {
                git_card = git_card.child(div().text_xs().text_color(surfaces.mut_fg).child(t(
                    "Working tree is clean with no uncommitted changes.",
                    "工作区当前干净，没有未提交修改。",
                )));
            } else {
                let limit = if expanded { total } else { PREVIEW_GIT_CHANGES };
                git_card = git_card.child(
                    col()
                        .gap_0p5()
                        .children(self.view.files.iter().take(limit).enumerate().map(
                            |(idx, change)| {
                                let target = work_dir.map(|dir| {
                                    Arc::<Path>::from(dunce::simplified(&dir.join(&change.path)))
                                });
                                let badge = format!("{} · {}", change.status, change.area.title());
                                clickable_file_row(
                                    SharedString::from(format!("details-git-{idx}-{}", task.slug)),
                                    change.path.clone(),
                                    Some(badge),
                                    target,
                                    weak.clone(),
                                    surfaces,
                                    cx,
                                )
                            },
                        )),
                );
                if total > PREVIEW_GIT_CHANGES {
                    git_card = git_card.child(section_expand_button(
                        SharedString::from(format!("details-toggle-git-{}", task.slug)),
                        expanded,
                        tf!("Show all {total} changes", "展开全部 {total} 处变更"),
                        DetailsSection::GitChanges,
                        weak.clone(),
                        surfaces,
                    ));
                }
            }
            container = container.child(git_card);
        }

        // 5. Attachments (history + draft)
        let drafts = chat.map_or(&[][..], |c| c.draft_attachments.as_slice());
        if !drafts.is_empty() || stats.image_attachments > 0 {
            let mut card = details_card(surfaces).child(section_title(
                t("Attachment Context", "附件上下文"),
                Some(tf!(
                    "History images {} · Draft {}",
                    "历史图 {} · 待发 {}",
                    stats.image_attachments,
                    drafts.len()
                )),
                surfaces,
            ));
            for (idx, draft) in drafts.iter().enumerate() {
                let (label, detail) = match &draft.kind {
                    DraftKind::Image(img, _) => (
                        img.name.clone(),
                        format!("{}×{} · {}", img.width, img.height, img.mime_type),
                    ),
                    DraftKind::File(file, _) => (file.name.clone(), file.uri.clone()),
                    DraftKind::Context(ctx) => (
                        ctx.label.clone(),
                        if ctx.summary.is_empty() {
                            t("Web context", "网页上下文").to_owned()
                        } else {
                            ctx.summary.clone()
                        },
                    ),
                };
                card = card.child(
                    row()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child({
                            let tip = label.clone();
                            div()
                                .id(SharedString::from(format!(
                                    "details-draft-att-{idx}-{label}"
                                )))
                                .min_w_0()
                                .truncate()
                                .text_color(surfaces.soft)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                })
                                .child(label)
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(surfaces.mut_fg)
                                .child(detail),
                        ),
                );
            }
            container = container.child(card);
        }

        // 6. Available slash commands & skills
        let commands = chat.map_or(&[][..], |c| c.available_commands.as_slice());
        let commands_expanded = self
            .chats
            .details_expanded
            .contains(&DetailsSection::Commands);
        let mut cmd_card = details_card(surfaces).child(section_title(
            t("Available Commands & Skills", "可用命令与技能"),
            Some(tf!("{}", "{} 个", commands.len())),
            surfaces,
        ));
        if commands.is_empty() {
            cmd_card = cmd_card.child(div().text_xs().text_color(surfaces.mut_fg).child(t(
                "Current runtime reported no additional slash commands.",
                "当前运行时未上报额外斜杠命令。",
            )));
        } else {
            let limit = if commands_expanded {
                commands.len()
            } else {
                PREVIEW_COMMANDS
            };
            cmd_card = cmd_card.child(col().gap_1p5().children(commands.iter().take(limit).map(
                |cmd| {
                    let kind = cmd
                        .meta
                        .as_ref()
                        .and_then(|meta| meta.get("kind"))
                        .and_then(|value| value.as_str());
                    let (prefix, kind_badge) = match kind {
                        Some("skill") => ("$", Some("Skill")),
                        Some("prompt") => ("/", Some("Prompt")),
                        Some("command") => ("/", Some(t("Command", "命令"))),
                        _ => ("/", None),
                    };
                    col()
                        .w_full()
                        .min_w_0()
                        .px_2p5()
                        .py_2()
                        .gap_1()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(
                            row()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(5.))
                                        .bg(cx.theme().ring.opacity(0.1))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().ring)
                                        .child(format!("{prefix}{}", cmd.name)),
                                )
                                .when_some(kind_badge, |r, badge| {
                                    r.child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(surfaces.over)
                                            .text_size(px(10.))
                                            .text_color(surfaces.mut_fg)
                                            .child(badge),
                                    )
                                }),
                        )
                        .when(!cmd.description.trim().is_empty(), |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_xs()
                                    .line_height(rems(1.45))
                                    .text_color(surfaces.sub)
                                    .child(cmd.description.clone()),
                            )
                        })
                },
            )));
            if commands.len() > PREVIEW_COMMANDS {
                cmd_card = cmd_card.child(section_expand_button(
                    SharedString::from(format!("details-toggle-commands-{}", task.slug)),
                    commands_expanded,
                    tf!("Show all {} commands", "展开全部 {} 个命令", commands.len()),
                    DetailsSection::Commands,
                    weak.clone(),
                    surfaces,
                ));
            }
        }
        container = container.child(cmd_card);

        container
    }

    #[allow(clippy::too_many_arguments)]
    fn render_details_prompts(
        &self,
        task: &Conversation,
        chat: Option<&Chat>,
        queue: Option<&VecDeque<QueuedMessage>>,
        stats: &TranscriptStats,
        injected: Option<(String, bool)>,
        weak: WeakEntity<Self>,
        surfaces: &Surfaces,
        cx: &App,
    ) -> Div {
        let mut container = col();

        // 1. System / Host injected prompt
        let host_expanded = self
            .chats
            .details_expanded
            .contains(&DetailsSection::HostPrompt);
        let mut system_card = details_card(surfaces);
        if let Some((text, active)) = injected {
            let chars = text.chars().count();
            let est_tok = estimate_tokens_from_text(&text);
            let status_note = if active {
                t("Injected", "已注入")
            } else {
                t("Preview", "注入预览")
            };
            let (collapsed_preview, can_expand) =
                preview_lines(&text, PREVIEW_HOST_PROMPT_LINES, PREVIEW_HOST_PROMPT_CHARS);
            let display_text = if host_expanded || !can_expand {
                truncate_preview(&text, MAX_PROMPT_PREVIEW_CHARS).0
            } else {
                collapsed_preview
            };
            system_card = system_card
                .child(
                    row()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(surfaces.sub)
                                .child(t("Host Injected Prompt", "宿主注入提示词")),
                        )
                        .child(
                            row()
                                .min_w_0()
                                .gap_1()
                                .child({
                                    let summary = tf!(
                                        "{status_note} · {chars} chars · ~{est_tok} tok",
                                        "{status_note} · {chars} 字 · ~{est_tok} tok"
                                    );
                                    let tip = summary.clone();
                                    super::label("details-host-stats", summary)
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(surfaces.mut_fg)
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip.clone()).build(window, cx)
                                        })
                                })
                                .child(copy_icon_button(
                                    SharedString::from(format!("details-copy-host-{}", task.slug)),
                                    text,
                                    t("Copy host injected prompt", "复制宿主注入提示词"),
                                )),
                        ),
                )
                .child(
                    div()
                        .id("details-host-content")
                        .role(Role::Document)
                        .aria_label(display_text.clone())
                        .w_full()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(render_prompt_markdown(
                            SharedString::from(format!(
                                "details-host-prompt-md-{}-{host_expanded}",
                                task.slug
                            )),
                            display_text,
                            surfaces,
                            cx,
                        )),
                )
                .when(can_expand, |d| {
                    d.child(section_expand_button(
                        SharedString::from(format!("details-toggle-host-{}", task.slug)),
                        host_expanded,
                        t("Show full prompt", "展开完整提示词").to_owned(),
                        DetailsSection::HostPrompt,
                        weak.clone(),
                        surfaces,
                    ))
                });
        } else {
            system_card = system_card
                .child(section_title(
                    t("Host Injected Prompt", "宿主注入提示词"),
                    Some(t("Disabled", "未启用").into()),
                    surfaces,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(surfaces.mut_fg)
                        .child(t(
                            "No sibling yi CLI host context detected; no host prompt is injected for this session.",
                            "未检测到同目录 yi CLI 宿主上下文，本次会话无宿主提示词注入。",
                        )),
                );
        }
        container = container.child(system_card);

        // 1b. Fork inherited context (if this session was forked)
        if let Some((fork, already_injected)) = chat.and_then(|c| {
            c.fork_context
                .as_ref()
                .map(|f| (f, true))
                .or_else(|| c.pending_fork.as_ref().map(|f| (f, false)))
        }) {
            let fork_expanded = self
                .chats
                .details_expanded
                .contains(&DetailsSection::ForkContext);
            let chars = fork.context_prompt.chars().count();
            let est_tok = estimate_tokens_from_text(&fork.context_prompt);
            let status_note = if already_injected {
                t("Injected", "已注入")
            } else {
                t("Pending", "待注入")
            };
            let (collapsed_preview, can_expand) = preview_lines(
                &fork.context_prompt,
                PREVIEW_HOST_PROMPT_LINES,
                PREVIEW_HOST_PROMPT_CHARS,
            );
            let display_text = if fork_expanded || !can_expand {
                truncate_preview(&fork.context_prompt, MAX_PROMPT_PREVIEW_CHARS).0
            } else {
                collapsed_preview
            };
            let fork_card = details_card(surfaces)
                .child(
                    row()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .gap_2()
                        .child(
                            row()
                                .min_w_0()
                                .flex_shrink_0()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(surfaces.sub)
                                        .child(t("Fork Inherited Context", "分叉继承上下文")),
                                )
                                .child(status_pill(
                                    if fork.message_count == 1 {
                                        t("1 message", "1 条历史").into()
                                    } else {
                                        tf!("{} messages", "{} 条历史", fork.message_count)
                                    },
                                    cx.theme().ring,
                                    surfaces,
                                )),
                        )
                        .child(
                            row()
                                .min_w_0()
                                .gap_1()
                                .child({
                                    let summary = tf!(
                                        "{status_note} · {chars} chars · ~{est_tok} tok",
                                        "{status_note} · {chars} 字 · ~{est_tok} tok"
                                    );
                                    let tip = summary.clone();
                                    div()
                                        .id(SharedString::from(format!(
                                            "details-fork-stats-{}",
                                            task.slug
                                        )))
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(surfaces.mut_fg)
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip.clone()).build(window, cx)
                                        })
                                        .child(summary)
                                })
                                .child(copy_icon_button(
                                    SharedString::from(format!("details-copy-fork-{}", task.slug)),
                                    fork.context_prompt.clone(),
                                    t("Copy fork context", "复制分叉上下文"),
                                )),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(render_prompt_markdown(
                            SharedString::from(format!(
                                "details-fork-prompt-md-{}-{fork_expanded}",
                                task.slug
                            )),
                            display_text,
                            surfaces,
                            cx,
                        )),
                )
                .when(can_expand, |d| {
                    d.child(section_expand_button(
                        SharedString::from(format!("details-toggle-fork-{}", task.slug)),
                        fork_expanded,
                        t("Show full fork context", "展开完整分叉上下文").to_owned(),
                        DetailsSection::ForkContext,
                        weak.clone(),
                        surfaces,
                    ))
                });
            container = container.child(fork_card);
        }

        // 2. User prompts history
        let mut history_card = details_card(surfaces).child(section_title(
            t("User Prompt History", "用户提示词记录"),
            Some(tf!(
                "{} items · {} chars",
                "{} 条 · {} 字",
                stats.prompts.len(),
                format_tokens_exact(stats.user_chars as u64)
            )),
            surfaces,
        ));
        if stats.prompts.is_empty() {
            history_card =
                history_card.child(div().text_xs().text_color(surfaces.mut_fg).child(t(
                    "No user prompts have been sent in this session yet.",
                    "当前会话还没有已发送的用户提示词。",
                )));
        } else {
            for record in &stats.prompts {
                let chars = record.text.chars().count();
                let est_tok = estimate_tokens_from_text(&record.text);
                let (preview, _) = truncate_preview(&record.text, MAX_PROMPT_PREVIEW_CHARS);
                history_card = history_card.child(
                    col()
                        .w_full()
                        .p_2p5()
                        .gap_1p5()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .gap_2()
                                .child(
                                    row()
                                        .flex_wrap()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(cx.theme().foreground)
                                                .child(format!("#{}", record.index)),
                                        )
                                        .when_some(record.ended_at, |r, time| {
                                            r.child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(surfaces.mut_fg)
                                                    .child(format_time(time)),
                                            )
                                        })
                                        .when_some(record.steer, |r, steer| {
                                            let accent = match steer {
                                                SteerStatus::Pending => surfaces.info,
                                                SteerStatus::Confirmed => cx.theme().ring,
                                                SteerStatus::Unconfirmed => surfaces.warning,
                                            };
                                            r.child(status_pill(
                                                steer.label().into(),
                                                accent,
                                                surfaces,
                                            ))
                                        })
                                        .when(record.images > 0, |r| {
                                            r.child(status_pill(
                                                if record.images == 1 {
                                                    t("1 image", "1 张图").into()
                                                } else {
                                                    tf!("{} images", "{} 张图", record.images)
                                                },
                                                cx.theme().ring,
                                                surfaces,
                                            ))
                                        }),
                                )
                                .child(
                                    row()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(surfaces.mut_fg)
                                                .child(tf!(
                                                    "{chars} chars · ~{est_tok} tok",
                                                    "{chars} 字 · ~{est_tok} tok"
                                                )),
                                        )
                                        .child(copy_icon_button(
                                            SharedString::from(format!(
                                                "details-copy-prompt-{}-{}",
                                                task.slug, record.index
                                            )),
                                            record.text.clone(),
                                            t("Copy prompt", "复制此提示词"),
                                        )),
                                ),
                        )
                        .child(render_prompt_markdown(
                            SharedString::from(format!(
                                "details-user-prompt-md-{}-{}",
                                task.slug, record.index
                            )),
                            preview,
                            surfaces,
                            cx,
                        )),
                );
            }
        }
        container = container.child(history_card);

        // 3. Queued prompts
        if let Some(queue) = queue
            && !queue.is_empty()
        {
            let mut queue_card = details_card(surfaces).child(section_title(
                t("Send Queue", "待发送队列"),
                Some(tf!("{}", "{} 条", queue.len())),
                surfaces,
            ));
            for (idx, item) in queue.iter().enumerate() {
                let (preview, _) = truncate_preview(&item.text, MAX_PROMPT_PREVIEW_CHARS);
                queue_card = queue_card.child(
                    col()
                        .w_full()
                        .p_2()
                        .gap_1()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(
                            row()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().ring)
                                        .child(tf!("Queued #{}", "排队 #{}", idx + 1)),
                                )
                                .child(copy_icon_button(
                                    SharedString::from(format!(
                                        "details-copy-queue-{}-{}",
                                        task.slug, idx
                                    )),
                                    item.text.clone(),
                                    t("Copy queued message", "复制排队消息"),
                                )),
                        )
                        .child(render_prompt_markdown(
                            SharedString::from(format!(
                                "details-queue-prompt-md-{}-{idx}",
                                task.slug
                            )),
                            preview,
                            surfaces,
                            cx,
                        )),
                );
            }
            container = container.child(queue_card);
        }

        // 4. Current composer draft
        let draft = if let Some(surface) = self.surface_for_slug(&task.slug) {
            self.chat_surface_input(surface)
                .read(cx)
                .value()
                .to_string()
        } else {
            chat.map(|c| c.draft.clone()).unwrap_or_default()
        };
        if !draft.trim().is_empty() {
            let chars = draft.chars().count();
            let est_tok = estimate_tokens_from_text(&draft);
            let (preview, _) = truncate_preview(&draft, MAX_PROMPT_PREVIEW_CHARS);
            container = container.child(
                details_card(surfaces)
                    .child(section_title(
                        t("Current Draft", "当前输入草稿"),
                        Some(tf!(
                            "{chars} chars · ~{est_tok} tok",
                            "{chars} 字 · ~{est_tok} tok"
                        )),
                        surfaces,
                    ))
                    .child(
                        div()
                            .w_full()
                            .p_2()
                            .rounded(px(8.))
                            .bg(surfaces.inset)
                            .border_1()
                            .border_color(surfaces.line)
                            .child(render_prompt_markdown(
                                SharedString::from(format!(
                                    "details-draft-prompt-md-{}",
                                    task.slug
                                )),
                                preview,
                                surfaces,
                                cx,
                            )),
                    ),
            );
        }

        container
    }
}

fn render_prompt_markdown(
    id: impl Into<ElementId>,
    text: String,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    div()
        .w_full()
        .min_w_0()
        .text_xs()
        .line_height(rems(1.5))
        .text_color(surfaces.soft)
        .child(crate::ui::appearance::markdown_accent(
            crate::ui::markdown_image::attach_text_view(
                TextView::markdown(id, super::transcript::delimit_bare_urls(&text).into_owned())
                    .markdown_extensions(crate::ui::math::extensions())
                    .style(
                        TextViewStyle::default()
                            .paragraph_gap(rems(0.45))
                            .code_block(
                                StyleRefinement::default()
                                    .pl_2p5()
                                    .pr_8()
                                    .py_2()
                                    .rounded(px(8.))
                                    .bg(surfaces.over)
                                    .border_1()
                                    .border_color(surfaces.line)
                                    .text_xs()
                                    .line_height(rems(1.45)),
                            )
                            .table(StyleRefinement::default().bg(surfaces.over))
                            .table_head(crate::ui::appearance::markdown_table_head_style(cx)),
                    )
                    .scrollable(false)
                    .selectable(true)
                    .code_block_actions(|block, _, _| {
                        Clipboard::new("copy-prompt-code")
                            .value(block.code())
                            .small()
                    }),
                None,
                None,
            ),
            cx,
        ))
}

fn section_expand_button(
    id: SharedString,
    expanded: bool,
    expand_label: String,
    section: DetailsSection,
    weak: WeakEntity<Workspace>,
    surfaces: &Surfaces,
) -> Stateful<Div> {
    let hover_bg = surfaces.over;
    let soft_fg = surfaces.soft;
    let label = if expanded {
        t("Collapse", "收起").to_owned()
    } else {
        expand_label
    };
    let icon = if expanded {
        Asset::ChevronUp
    } else {
        Asset::ChevronDown
    };
    row()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .w_full()
        .h(px(28.))
        .mt_0p5()
        .px_2()
        .gap_1()
        .justify_center()
        .rounded(px(7.))
        .bg(surfaces.inset)
        .border_1()
        .border_color(surfaces.line)
        .text_xs()
        .text_color(surfaces.sub)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(soft_fg))
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |workspace, cx| {
                if !workspace.chats.details_expanded.remove(&section) {
                    workspace.chats.details_expanded.insert(section);
                }
                cx.notify();
            });
        })
        .child(label)
        .child(Icon::new(icon).with_size(px(12.)))
}

fn status_pill(label: String, accent: Hsla, surfaces: &Surfaces) -> Div {
    div()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(accent.opacity(0.12))
        .border_1()
        .border_color(accent.opacity(0.24))
        .text_size(px(11.))
        .text_color(surfaces.soft)
        .child(label)
}

fn clickable_file_row(
    id: SharedString,
    label: String,
    badge: Option<String>,
    target: Option<Arc<Path>>,
    weak: WeakEntity<Workspace>,
    surfaces: &Surfaces,
    cx: &App,
) -> Stateful<Div> {
    let hover_bg = surfaces.over;
    let can_open = target.is_some();
    let tip = target
        .as_ref()
        .map(|file| file.display().to_string())
        .unwrap_or_else(|| label.clone());
    row()
        .id(id)
        .role(if can_open { Role::Button } else { Role::Label })
        .aria_label(label.clone())
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .gap_2()
        .rounded(px(7.))
        .text_xs()
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .when(can_open, |d| {
            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
        })
        .child(
            Icon::new(Asset::FileText)
                .with_size(px(13.))
                .text_color(surfaces.mut_fg),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(surfaces.soft)
                .child(label),
        )
        .when_some(badge, |d, badge| {
            d.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(surfaces.mut_fg)
                    .child(badge),
            )
        })
        .when_some(target, |d, file| {
            d.on_click(move |_, window, cx| {
                let _ = weak.update(cx, |workspace, cx| {
                    workspace.click(Click::SideTab(SideTab::Files), window, cx);
                    if let Some(tree) = &workspace.panels.files {
                        tree.update(cx, |tree, cx| {
                            tree.open_preview(file.clone(), None, cx);
                        });
                    }
                });
            })
        })
}

#[cfg(test)]
mod tests {
    use super::{
        Agent, Chat, ContextUsage, Conversation, Entry, MessageDetails, Phase, RoleInChat,
        TokenBreakdown, Tool, ToolCallId, ToolCallStatus, TranscriptStats, Workspace, acp,
        display_relative_path, estimate_tokens_from_text, format_tokens, format_tokens_exact,
        markdown_filename, normalize_tool_path, preview_lines, resolve_workspace_file,
        usage_percent,
    };
    use std::{path::Path, time::Duration};

    #[test]
    fn creates_valid_markdown_filenames_from_session_titles() {
        let cases = [
            (" 中文:复盘/? ", "中文_复盘__.md"),
            (".. .", "session-123.md"),
            ("CON.日志", "_CON.日志.md"),
            ("lpt² .日志", "_lpt² .日志.md"),
            ("COM10", "COM10.md"),
        ];
        for (title, expected) in cases {
            assert_eq!(markdown_filename(title, "session-123"), expected);
        }
    }

    #[test]
    fn builds_the_markdown_copied_as_session_details() {
        let root = tempfile::tempdir().unwrap();
        let worktree = root.path().join("其他工作树");
        let result = crate::command::command(Path::new("git.exe"))
            .args([
                "init",
                "--initial-branch=summary-target",
                "--separate-git-dir",
            ])
            .arg(root.path().join("metadata"))
            .arg(&worktree)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.path().join("gitconfig"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(worktree.join(".git").is_file());
        let task = Conversation {
            name: "会话验收".into(),
            slug: "load-export-p2".into(),
            agent: Agent::AntigravityChat,
            acp: Some(acp::SavedSession {
                id: "mock-session-id".into(),
                cwd: worktree.clone(),
            }),
            archived: false,
            closed: false,
            draft: false,
            pending_bot_topic: false,
            permission_mode: None,
            bot_id: None,
            helper_for: None,
            allow_delegation: false,
            side_chat: false,
            schedule_id: None,
            extensions: None,
        };
        let mut chat = Chat::default();
        let long_prompt = format!("{}完整提示词末尾", "汉".repeat(4_001));
        chat.entries.extend([
            Entry::Message(RoleInChat::User, None, "第一轮 **Markdown**".into(), None),
            Entry::Message(RoleInChat::User, None, long_prompt.clone(), None),
            Entry::Message(
                RoleInChat::Agent,
                None,
                "模拟回复正文".into(),
                Some(MessageDetails {
                    elapsed: Some(Duration::from_secs(12)),
                    ..Default::default()
                }),
            ),
        ]);
        chat.tools
            .insert(ToolCallId::from("mock-tool"), Tool::default());
        chat.usage = ContextUsage {
            context_used: Some(10),
            context_size: Some(40),
            total: Some(TokenBreakdown {
                total: 13,
                input: 8,
                cached_input: 2,
                output: 4,
                reasoning: 1,
                ..Default::default()
            }),
            ..Default::default()
        };
        let markdown = Workspace::build_session_summary_markdown(
            &task,
            Some("模拟工作区"),
            Some(&worktree),
            Some(&chat),
            Some("模拟注入指令"),
        );
        for text in [
            "# Session Details · 会话验收",
            "- Provider: Antigravity",
            "- Local Session ID: `load-export-p2`",
            "- Provider Session ID: `mock-session-id`",
            "- Workspace: 模拟工作区",
            "- Git Branch: `summary-target`",
            "- Context Window: 10 / 40 tokens (25.0%)",
            "- Cumulative Tokens: total 13 (input 8 / cached 2 / output 4 / reasoning 1)",
            "- Conversation Stats: 2 prompts · 1 replies · 1 tool calls · elapsed 12s",
            "## Injected Prompt\n模拟注入指令",
            "## User Prompts\n### #1\n第一轮 **Markdown**\n### #2\n",
            &long_prompt,
        ] {
            assert!(markdown.contains(text), "missing session detail: {text}");
        }
        assert!(!markdown.contains("模拟回复正文"));

        let unloaded =
            Workspace::build_session_summary_markdown(&task, None, Some(&worktree), None, None);
        assert!(unloaded.contains("- Git Branch: `summary-target`"));
        assert!(unloaded.contains("- Conversation Stats: session history not loaded"));
        assert!(!unloaded.contains("0 prompts"));

        chat.core.phase = Phase::LoadingConfig;
        let loading = Workspace::build_session_summary_markdown(
            &task,
            None,
            Some(root.path()),
            Some(&chat),
            None,
        );
        assert!(loading.contains("- Conversation Stats: session history not loaded"));
        assert!(!loading.contains("## User Prompts"));
        assert!(!loading.contains("Cumulative Tokens"));
        assert!(!loading.contains("Git Branch"));

        chat.core.phase = Phase::Idle;
        chat.usage.mark_compacted_pending_refresh();
        let compacted = Workspace::build_session_summary_markdown(
            &task,
            Some("模拟工作区"),
            Some(&worktree),
            Some(&chat),
            None,
        );
        assert!(
            compacted.contains(
                "- Context Window: compacted, pending next message refresh (window limit 40 tokens)"
            ),
            "compacted markdown should explain pending refresh: {compacted}"
        );
    }

    #[test]
    fn formats_token_counts_compactly_and_with_commas() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(842), "842");
        assert_eq!(format_tokens(1_250), "1.25k");
        assert_eq!(format_tokens(18_420), "18.4k");
        assert_eq!(format_tokens(272_000), "272.0k");
        assert_eq!(format_tokens(1_250_000), "1.25M");
        assert_eq!(format_tokens(357_240_000), "357.2M");
        assert_eq!(format_tokens(1_250_000_000), "1.25B");
        assert_eq!(format_tokens(12_500_000_000), "12.5B");

        assert_eq!(format_tokens_exact(0), "0");
        assert_eq!(format_tokens_exact(999), "999");
        assert_eq!(format_tokens_exact(12_345), "12,345");
        assert_eq!(format_tokens_exact(1_234_567), "1,234,567");
    }

    #[test]
    fn estimates_tokens_and_usage_percent() {
        assert_eq!(estimate_tokens_from_text(""), 0);
        assert!(estimate_tokens_from_text("hello world") >= 3);
        assert!(estimate_tokens_from_text("你好世界测试上下文") >= 6);

        let usage = ContextUsage {
            context_used: Some(50_000),
            context_size: Some(200_000),
            ..Default::default()
        };
        let (pct, used, size) = usage_percent(&usage).expect("usage percentage");
        assert!((pct - 25.0).abs() < 0.01);
        assert_eq!(used, 50_000);
        assert_eq!(size, 200_000);
    }

    #[test]
    fn aggregates_transcript_stats() {
        let mut chat = Chat::default();
        chat.entries.push(Entry::Message(
            RoleInChat::User,
            Some("u1".into()),
            "分析一下当前会话".into(),
            None,
        ));
        chat.entries.push(Entry::Thought {
            id: None,
            text: "思考中".into(),
            expanded: false,
        });
        chat.entries.push(Entry::Message(
            RoleInChat::Agent,
            Some("a1".into()),
            "这是回复内容".into(),
            Some(MessageDetails {
                elapsed: Some(Duration::from_secs(12)),
                ..MessageDetails::default()
            }),
        ));
        let tool = Tool {
            title: "Read".into(),
            status: ToolCallStatus::Completed,
            ..Tool::default()
        };
        chat.tools.insert(ToolCallId::from("t1"), tool);
        let stats = TranscriptStats::from_chat(Some(&chat));
        assert_eq!(stats.user_messages, 1);
        assert_eq!(stats.agent_messages, 1);
        assert_eq!(stats.thought_blocks, 1);
        assert_eq!(stats.tool_total, 1);
        assert_eq!(stats.total_elapsed, Duration::from_secs(12));
        assert_eq!(stats.prompts.len(), 1);
        assert_eq!(stats.prompts[0].text, "分析一下当前会话");
    }

    #[test]
    fn normalizes_leading_slash_and_file_uri_windows_paths() {
        let work_dir = Path::new(r"D:\code\yi-code");

        assert_eq!(
            normalize_tool_path("/D:/code/yi-code/src/ui.rs"),
            Path::new(r"D:\code\yi-code\src\ui.rs")
        );
        assert_eq!(
            normalize_tool_path("file:///D:/code/yi-code/src/ui.rs"),
            Path::new(r"D:\code\yi-code\src\ui.rs")
        );
        assert_eq!(
            display_relative_path("/D:/code/yi-code/src/ui.rs", Some(work_dir)),
            ("src/ui.rs".to_owned(), true)
        );
        assert_eq!(
            display_relative_path("/C:/Users/86572/.cargo/a.rs", Some(work_dir)),
            ("C:/Users/86572/.cargo/a.rs".to_owned(), false)
        );
        assert_eq!(
            display_relative_path("D:/图像.png", Some(Path::new("D:/a"))),
            ("D:/图像.png".to_owned(), false)
        );
        let resolved =
            resolve_workspace_file("/D:/code/yi-code/src/ui.rs", Some(work_dir)).expect("path");
        assert!(!resolved.to_string_lossy().starts_with('/'));
        assert!(resolved.is_absolute());
    }

    #[test]
    fn previews_long_prompts_by_lines_and_chars() {
        assert_eq!(preview_lines("a\nb\nc", 5, 100), ("a\nb\nc".into(), false));
        let (clipped, truncated) = preview_lines("1\n2\n3\n4\n5\n6", 5, 100);
        assert!(truncated);
        assert_eq!(clipped, "1\n2\n3\n4\n5\n…");

        let long_line = "x".repeat(40);
        let (clipped_chars, truncated_chars) = preview_lines(&long_line, 5, 10);
        assert!(truncated_chars);
        assert_eq!(clipped_chars, format!("{}…", "x".repeat(10)));
    }
}

#[cfg(test)]
mod details_tooltip_tests {
    use super::{ContextUsage, DetailsTab, TokenBreakdown};
    use crate::agent::Agent;
    use crate::store::Store;
    use crate::ui::Workspace;
    use crate::ui::acp_chat::Phase;
    use gpui::{AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled, Window};

    #[gpui::test]
    fn context_tab_cumulative_metric_chips_have_unique_ids_and_show_tooltips(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::CodexChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        struct DetailsHarness {
            workspace: gpui::Entity<Workspace>,
            slug: String,
        }

        impl Render for DetailsHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let weak = self.workspace.downgrade();
                let ws = self.workspace.read(cx);
                gpui::div()
                    .w(gpui::px(464.))
                    .child(ws.render_session_details(&self.slug, weak, 480., cx))
            }
        }

        let (_view, cx) = cx.add_window_view(|w, cx| {
            let workspace = cx.new(|cx| {
                let mut ws = Workspace::new(unavailable_dir, w, cx);
                ws.error = None;
                ws.view.library = store.library.clone();
                ws.view.work_dir = store.library.directory().map(std::path::Path::to_path_buf);
                ws.chats.details_tab = DetailsTab::Context;
                let chat = ws.chats.tasks.entry(slug.clone()).or_default();
                chat.core.phase = Phase::Idle;
                chat.usage = ContextUsage {
                    last: Some(TokenBreakdown {
                        total: 165_200,
                        input: 164_800,
                        cached_input: 164_700,
                        cache_write: 0,
                        output: 353,
                        reasoning: 15,
                    }),
                    total: Some(TokenBreakdown {
                        total: 357_240_000,
                        input: 356_520_000,
                        cached_input: 337_810_000,
                        cache_write: 0,
                        output: 731_700,
                        reasoning: 125_000,
                    }),
                    ..Default::default()
                };
                ws
            });
            DetailsHarness {
                workspace,
                slug: slug.clone(),
            }
        });

        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }

        let last_total = cx
            .debug_bounds("details-metric-context-last-total")
            .expect("last turn total chip should render");
        let cumulative_total = cx
            .debug_bounds("details-metric-context-total-total")
            .expect("cumulative total chip should render");
        assert!(
            cumulative_total.top() > last_total.bottom(),
            "cumulative chips should render in their own row below last turn chips"
        );

        // Hovering the second row's total chip must display a tooltip (fails if IDs collide).
        cx.simulate_mouse_move(cumulative_total.center(), None, Default::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update(|w, cx| w.draw(cx).clear(cx));
        }
        assert!(
            cx.debug_bounds("tooltip-popup").is_some(),
            "hovering a cumulative token metric chip should display its tooltip"
        );
    }
}
