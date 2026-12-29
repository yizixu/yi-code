use gpui::{
    component::text::{MarkdownExtensions, MarkdownNode, MarkdownParseContext, markdown_ast::Node},
    prelude::*,
    *,
};
use mermaid_rs_renderer::{
    DiagramKind, Graph, LayoutConfig, Theme, compute_layout, parse_mermaid, render_svg,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::ThreadId,
};

const MAX_DIAGRAM_BYTES: usize = 32 * 1024;
const MAX_CACHED_DIAGRAMS: usize = 256;
const DIAGRAM_NODE_NAME: &str = "mermaid-diagram";

static MAIN_THREAD_ID: OnceLock<ThreadId> = OnceLock::new();
static LAST_DARK_THEME: AtomicBool = AtomicBool::new(true);
static CACHE_TICK: AtomicU64 = AtomicU64::new(1);

pub(super) fn register(extensions: MarkdownExtensions) -> MarkdownExtensions {
    extensions
        .block_parser(parse_diagram_block)
        .block_renderer(DIAGRAM_NODE_NAME, render_diagram_block)
}

/// Pre-renders fenced Mermaid/flowchart blocks from a Markdown message into `RENDER_CACHE`
/// on a background thread so UI layout hits the cache instead of rasterizing synchronously.
/// Renders from the last block backwards so bottom-most visible diagrams warm up first.
pub(super) fn prewarm_markdown(text: &str, dark: bool) {
    LAST_DARK_THEME.store(dark, Ordering::Relaxed);
    for mermaid in mermaid_blocks(text).into_iter().rev().flatten() {
        let _ = render_mermaid_image(&mermaid, dark);
    }
}

pub(super) fn mermaid_blocks(text: &str) -> Vec<anyhow::Result<String>> {
    let mut blocks = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let fence_char = if trimmed.starts_with("```") {
            '`'
        } else if trimmed.starts_with("~~~") {
            '~'
        } else {
            continue;
        };
        let fence_len = trimmed
            .bytes()
            .take_while(|&b| b == fence_char as u8)
            .count();
        let lang = trimmed[fence_len..].trim();
        let lang_token = lang.split_whitespace().next().unwrap_or("");
        let mut body = String::new();
        let mut closed = false;
        for body_line in lines.by_ref() {
            let b_trim = body_line.trim_start();
            if b_trim
                .bytes()
                .take_while(|&b| b == fence_char as u8)
                .count()
                >= fence_len
                && b_trim[fence_len..].trim().is_empty()
            {
                closed = true;
                break;
            }
            body.push_str(body_line);
            body.push('\n');
        }
        if matches!(
            lang_token.to_ascii_lowercase().as_str(),
            "mermaid" | "flowchart" | "flow"
        ) {
            blocks.push(if closed {
                normalize_diagram_source(lang_token, &body)
                    .ok_or_else(|| anyhow::anyhow!("流程图为空或超过 32 KB，请按模块生成"))
            } else {
                Err(anyhow::anyhow!("流程图被截断，请按模块重新生成"))
            });
        }
    }
    blocks
}

struct DiagramSource {
    mermaid: String,
}

struct RenderedDiagram {
    image: Arc<RenderImage>,
    width: f32,
    height: f32,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct CacheKey {
    mermaid: String,
    dark: bool,
}

#[derive(Clone)]
enum CacheEntry {
    Pending,
    Ready {
        diagram: Option<Arc<RenderedDiagram>>,
        last_used: u64,
    },
}

static RENDER_CACHE: LazyLock<Mutex<HashMap<CacheKey, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) struct DiagramNotifier;

struct DiagramNotifierGlobal(Entity<DiagramNotifier>);
impl Global for DiagramNotifierGlobal {}

pub(super) fn notifier(cx: &mut App) -> Entity<DiagramNotifier> {
    let _ = MAIN_THREAD_ID.set(std::thread::current().id());
    if let Some(theme) = cx.try_global::<gpui::component::theme::Theme>() {
        LAST_DARK_THEME.store(theme.is_dark(), Ordering::Relaxed);
    }
    if let Some(global) = cx.try_global::<DiagramNotifierGlobal>() {
        return global.0.clone();
    }
    let entity = cx.new(|_| DiagramNotifier);
    cx.set_global(DiagramNotifierGlobal(entity.clone()));
    entity
}

pub(super) fn contains_diagram_fence(text: &str) -> bool {
    text.contains("```mermaid")
        || text.contains("```flowchart")
        || text.contains("```flow")
        || text.contains("~~~mermaid")
        || text.contains("~~~flowchart")
        || text.contains("~~~flow")
}

fn strip_blockquote_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
        } else {
            return trimmed;
        }
    }
}

/// Returns true only when `source` is a complete, closed fenced code block.
/// While a reply is streaming an unclosed ```mermaid block, keeping it as a plain
/// code block prevents violent per-token height jumps and cache thrashing.
fn is_closed_code_fence(source: &str) -> bool {
    let mut lines = source.lines().filter(|l| !l.trim().is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    let Some(last) = lines.next_back() else {
        return false;
    };
    let open = strip_blockquote_prefix(first);
    let fence_ch = if open.starts_with("```") {
        b'`'
    } else if open.starts_with("~~~") {
        b'~'
    } else {
        return false;
    };
    let open_len = open.bytes().take_while(|&b| b == fence_ch).count();
    let close = strip_blockquote_prefix(last);
    let close_len = close.bytes().take_while(|&b| b == fence_ch).count();
    close_len >= open_len && close[close_len..].trim().is_empty()
}

fn parse_diagram_block(node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let Node::Code(code) = node else {
        return None;
    };
    let lang = code.lang.as_deref()?.trim();
    let source = cx.node_source(node)?;
    if !is_closed_code_fence(source) {
        return None;
    }
    let mermaid = normalize_diagram_source(lang, &code.value)?;
    // Validate syntax so invalid blocks stay as normal code blocks.
    let parsed = parse_mermaid(&mermaid).ok()?;
    if !graph_has_content(&parsed.graph) {
        return None;
    }
    // When running inside TextViewState's background parser thread, rasterize right away
    // so the UI transitions directly from code block to finished image without a placeholder flash.
    if MAIN_THREAD_ID
        .get()
        .is_some_and(|&main| std::thread::current().id() != main)
    {
        let dark = LAST_DARK_THEME.load(Ordering::Relaxed);
        let _ = render_mermaid_image(&mermaid, dark);
    }
    Some(MarkdownNode::new(DIAGRAM_NODE_NAME, DiagramSource { mermaid }).text(source.to_owned()))
}

fn graph_has_content(graph: &Graph) -> bool {
    match graph.kind {
        DiagramKind::Flowchart | DiagramKind::Class | DiagramKind::State | DiagramKind::Er => {
            !graph.nodes.is_empty() || !graph.edges.is_empty() || !graph.subgraphs.is_empty()
        }
        DiagramKind::Sequence => {
            !graph.sequence_participants.is_empty()
                || !graph.edges.is_empty()
                || !graph.sequence_notes.is_empty()
        }
        DiagramKind::Pie => !graph.pie_slices.is_empty(),
        DiagramKind::Gantt => !graph.gantt_tasks.is_empty(),
        _ => true,
    }
}

fn normalize_diagram_source(lang: &str, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DIAGRAM_BYTES {
        return None;
    }
    if lang.eq_ignore_ascii_case("mermaid") {
        return Some(trimmed.to_owned());
    }
    if lang.eq_ignore_ascii_case("flowchart") || lang.eq_ignore_ascii_case("flow") {
        if looks_like_mermaid_header(trimmed) {
            return Some(trimmed.to_owned());
        }
        if let Some(converted) = flowchart_js_to_mermaid(trimmed) {
            return Some(converted);
        }
        return Some(format!("flowchart TD\n{trimmed}"));
    }
    None
}

fn looks_like_mermaid_header(source: &str) -> bool {
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        return lower.starts_with("flowchart") || lower.starts_with("graph ") || lower == "graph";
    }
    false
}

/// Converts classic flowchart.js syntax (`st=>start: Start` / `st->op`) into Mermaid `flowchart TD`.
fn flowchart_js_to_mermaid(source: &str) -> Option<String> {
    let mut node_defs: Vec<(String, String, String)> = Vec::new();
    let mut edges: Vec<(String, Option<String>, String)> = Vec::new();
    let mut declared = HashSet::new();

    for raw_line in source.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        if let Some((id_part, rest)) = line.split_once("=>") {
            let id = sanitize_id(id_part.trim())?;
            let (kind_raw, label_raw) = rest.split_once(':').unwrap_or((rest, ""));
            let kind = kind_raw.trim().to_ascii_lowercase();
            // Strip optional `:>` link and `|flowstate` suffix from flowchart.js labels.
            let label = label_raw
                .split(":>")
                .next()
                .unwrap_or(label_raw)
                .split('|')
                .next()
                .unwrap_or(label_raw)
                .trim()
                .to_owned();
            declared.insert(id.clone());
            node_defs.push((id, kind, label));
            continue;
        }
        if line.contains("->") {
            let parts: Vec<&str> = line.split("->").collect();
            for pair in parts.windows(2) {
                let (from, label) = parse_flowjs_endpoint(pair[0])?;
                let (to, _) = parse_flowjs_endpoint(pair[1])?;
                edges.push((from, label, to));
            }
            continue;
        }
        return None;
    }

    if node_defs.is_empty() || edges.is_empty() {
        return None;
    }

    let mut out = String::from("flowchart TD\n");
    for (id, kind, label) in node_defs {
        let text = if label.is_empty() {
            id.clone()
        } else {
            escape_mermaid_label(&label)
        };
        let shape = match kind.as_str() {
            "start" | "end" => format!("{id}([\"{text}\"])"),
            "condition" => format!("{id}{{\"{text}\"}}"),
            "subroutine" => format!("{id}[[\"{text}\"]]"),
            "inputoutput" => format!("{id}[/\"{text}\"/]"),
            "parallel" => format!("{id}{{{{\"{text}\"}}}}"),
            _ => format!("{id}[\"{text}\"]"),
        };
        out.push_str("    ");
        out.push_str(&shape);
        out.push('\n');
    }
    for (from, label, to) in edges {
        out.push_str("    ");
        if let Some(label) = label {
            let escaped = escape_mermaid_label(&label).replace('|', "/");
            out.push_str(&format!("{from} -->|\"{escaped}\"| {to}\n"));
        } else {
            out.push_str(&format!("{from} --> {to}\n"));
        }
    }
    Some(out)
}

fn parse_flowjs_endpoint(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if let Some(open) = trimmed.find('(') {
        let close = trimmed.rfind(')')?;
        if close <= open {
            return None;
        }
        let id = sanitize_id(trimmed[..open].trim())?;
        let inner = trimmed[open + 1..close].trim();
        let label = inner
            .split(',')
            .map(str::trim)
            .find(|token| {
                !token.is_empty()
                    && !matches!(
                        token.to_ascii_lowercase().as_str(),
                        "left" | "right" | "top" | "bottom"
                    )
            })
            .map(str::to_owned);
        Some((id, label))
    } else {
        Some((sanitize_id(trimmed)?, None))
    }
}

fn sanitize_id(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn escape_mermaid_label(raw: &str) -> String {
    raw.replace('"', "&quot;")
}

pub(super) fn diagram_theme(dark: bool) -> Theme {
    let mut theme = Theme::modern();
    theme.font_family = "\"Microsoft YaHei\", \"Segoe UI\", sans-serif".to_owned();
    theme.font_size = 14.0;
    theme.background = "transparent".to_owned();
    if dark {
        theme.primary_color = "#1E293B".to_owned();
        theme.primary_border_color = "#818CF8".to_owned();
        theme.primary_text_color = "#F1F5F9".to_owned();
        theme.text_color = "#E2E8F0".to_owned();
        theme.line_color = "#94A3B8".to_owned();
        theme.secondary_color = "#172033".to_owned();
        theme.tertiary_color = "#1E293B".to_owned();
        theme.edge_label_background = "#0F172A".to_owned();
        theme.cluster_background = "#162032".to_owned();
        theme.cluster_border = "#475569".to_owned();
        theme.sequence_actor_fill = "#1E293B".to_owned();
        theme.sequence_actor_border = "#64748B".to_owned();
        theme.sequence_actor_line = "#64748B".to_owned();
        theme.sequence_note_fill = "#2D2A1E".to_owned();
        theme.sequence_note_border = "#A16207".to_owned();
        theme.sequence_activation_fill = "#334155".to_owned();
        theme.sequence_activation_border = "#64748B".to_owned();
    } else {
        theme.primary_color = "#EEF2FF".to_owned();
        theme.primary_border_color = "#6366F1".to_owned();
        theme.primary_text_color = "#1E293B".to_owned();
        theme.text_color = "#1E293B".to_owned();
        theme.line_color = "#475569".to_owned();
        theme.secondary_color = "#F1F5F9".to_owned();
        theme.tertiary_color = "#F8FAFC".to_owned();
        theme.edge_label_background = "#FFFFFF".to_owned();
        theme.cluster_background = "#F8FAFC".to_owned();
        theme.cluster_border = "#CBD5E1".to_owned();
    }
    theme
}

fn render_mermaid_uncached(mermaid: &str, dark: bool) -> Option<Arc<RenderedDiagram>> {
    std::panic::catch_unwind(|| {
        let parsed = parse_mermaid(mermaid).ok()?;
        let theme = diagram_theme(dark);
        let config = LayoutConfig::default();
        let layout = compute_layout(&parsed.graph, &theme, &config);
        let svg = render_svg(&layout, &theme, &config);
        let (image, width, height) =
            crate::file_preview::render_svg_sized(svg.as_bytes(), 2.0).ok()?;
        Some(Arc::new(RenderedDiagram {
            image,
            width,
            height,
        }))
    })
    .ok()
    .flatten()
}

fn next_cache_tick() -> u64 {
    CACHE_TICK.fetch_add(1, Ordering::Relaxed)
}

fn store_rendered(key: CacheKey, rendered: Option<Arc<RenderedDiagram>>) {
    if let Ok(mut cache) = RENDER_CACHE.lock() {
        if !cache.contains_key(&key) && cache.len() >= MAX_CACHED_DIAGRAMS {
            // Evict only the single least-recently-used Ready entry so visible diagrams never flash.
            let oldest = cache
                .iter()
                .filter_map(|(k, v)| match v {
                    CacheEntry::Ready { last_used, .. } => Some((k.clone(), *last_used)),
                    CacheEntry::Pending => None,
                })
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k);
            if let Some(evict_key) = oldest {
                cache.remove(&evict_key);
            }
        }
        cache.insert(
            key,
            CacheEntry::Ready {
                diagram: rendered,
                last_used: next_cache_tick(),
            },
        );
    }
}

fn render_mermaid_image(mermaid: &str, dark: bool) -> Option<Arc<RenderedDiagram>> {
    let key = CacheKey {
        mermaid: mermaid.to_owned(),
        dark,
    };
    if let Ok(mut cache) = RENDER_CACHE.lock()
        && let Some(CacheEntry::Ready { diagram, last_used }) = cache.get_mut(&key)
    {
        *last_used = next_cache_tick();
        return diagram.clone();
    }
    let rendered = render_mermaid_uncached(mermaid, dark);
    store_rendered(key, rendered.clone());
    rendered
}

fn render_diagram_block(node: &MarkdownNode, _: &mut Window, cx: &mut App) -> AnyElement {
    let Some(source) = node.data::<DiagramSource>() else {
        return node.as_text().to_owned().into_any_element();
    };
    let (dark, card_bg, border_color, muted_fg) =
        if let Some(theme) = cx.try_global::<gpui::component::theme::Theme>() {
            let dark = theme.is_dark();
            LAST_DARK_THEME.store(dark, Ordering::Relaxed);
            let card_bg = if dark {
                theme.secondary.opacity(0.45)
            } else {
                theme.secondary.opacity(0.55)
            };
            (dark, card_bg, theme.border, theme.muted_foreground)
        } else {
            (
                false,
                hsla(0., 0., 0.96, 0.55),
                hsla(0., 0., 0.85, 1.),
                hsla(0., 0., 0.45, 1.),
            )
        };
    let key = CacheKey {
        mermaid: source.mermaid.clone(),
        dark,
    };
    let cached = {
        let mut cache = RENDER_CACHE.lock().ok();
        match cache.as_deref_mut().and_then(|map| map.get_mut(&key)) {
            Some(CacheEntry::Ready { diagram, last_used }) => {
                *last_used = next_cache_tick();
                Some(CacheEntry::Ready {
                    diagram: diagram.clone(),
                    last_used: *last_used,
                })
            }
            Some(CacheEntry::Pending) => Some(CacheEntry::Pending),
            None => {
                if let Some(map) = cache.as_deref_mut() {
                    map.insert(key.clone(), CacheEntry::Pending);
                }
                None
            }
        }
    };
    match cached {
        Some(CacheEntry::Ready {
            diagram: Some(rendered),
            ..
        }) => div()
            .w_full()
            .my_2()
            .p_3()
            .rounded(px(10.))
            .bg(card_bg)
            .border_1()
            .border_color(border_color)
            .flex()
            .justify_center()
            .overflow_hidden()
            .child(
                img(rendered.image.clone())
                    .w(px(rendered.width))
                    .max_w_full()
                    .aspect_ratio(rendered.width / rendered.height),
            )
            .into_any_element(),
        Some(CacheEntry::Ready { diagram: None, .. }) => {
            node.as_text().to_owned().into_any_element()
        }
        Some(CacheEntry::Pending) => diagram_placeholder(card_bg, border_color, muted_fg),
        None => {
            let mermaid = source.mermaid.clone();
            cx.spawn(async move |cx| {
                let rendered = cx
                    .background_executor()
                    .spawn(async move { render_mermaid_uncached(&mermaid, dark) })
                    .await;
                store_rendered(key, rendered);
                cx.update(|cx| {
                    if let Some(global) = cx.try_global::<DiagramNotifierGlobal>() {
                        let entity = global.0.clone();
                        entity.update(cx, |_, cx| cx.notify());
                    }
                    cx.refresh_windows();
                });
            })
            .detach();
            diagram_placeholder(card_bg, border_color, muted_fg)
        }
    }
}

fn diagram_placeholder(card_bg: Hsla, border_color: Hsla, muted_fg: Hsla) -> AnyElement {
    div()
        .w_full()
        .h(px(120.))
        .my_2()
        .p_3()
        .rounded(px(10.))
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(muted_fg)
        .child("正在渲染图表…")
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::render_mermaid_image;
    use crate::ui::math::extensions;
    use gpui::{
        Context, ListAlignment, ListState, Render, TestAppContext, Window,
        base::text::editor_host::{BlockNode, FlowPosition, RenderContext, parse_markdown},
        div, list,
        prelude::*,
        px,
    };
    use std::sync::Arc;

    #[test]
    fn parses_mermaid_and_flowchart_fences_and_skips_incomplete_blocks() {
        let ext = Arc::new(extensions());

        let md_mermaid = "```mermaid\nflowchart TD\n    A[开始] --> B{判断条件}\n    B -->|是| C[执行任务]\n    B -->|否| D[结束]\n```";
        let blocks = parse_markdown(md_mermaid, ext.clone()).unwrap();
        assert!(matches!(blocks.as_slice(), [BlockNode::Custom { .. }]));

        let md_bare_flowchart = "```flowchart\nA[输入] --> B[处理] --> C[输出]\n```";
        let blocks = parse_markdown(md_bare_flowchart, ext.clone()).unwrap();
        assert!(matches!(blocks.as_slice(), [BlockNode::Custom { .. }]));

        let md_flowjs = "```flow\nst=>start: 开始\nop=>operation: 执行步骤\ncond=>condition: 是否通过?\ne=>end: 完成\nst->op->cond\ncond(yes)->e\ncond(no)->op\n```";
        let blocks = parse_markdown(md_flowjs, ext.clone()).unwrap();
        assert!(matches!(blocks.as_slice(), [BlockNode::Custom { .. }]));

        let md_empty = "```mermaid\nflowchart TD\n```";
        let blocks = parse_markdown(md_empty, ext.clone()).unwrap();
        assert!(!matches!(blocks.as_slice(), [BlockNode::Custom { .. }]));

        // Unclosed streaming fences must stay as plain code blocks so streaming never flickers.
        let md_streaming = "```mermaid\nflowchart TD\n    A[开始] --> B[处理中]";
        let blocks = parse_markdown(md_streaming, ext.clone()).unwrap();
        assert!(matches!(blocks.as_slice(), [BlockNode::CodeBlock(_)]));
    }

    #[test]
    fn renders_chinese_flowchart_in_light_and_dark_themes() {
        let src = "flowchart LR\n    A[用户请求] --> B{是否已归档}\n    B -->|是| C[隐藏跳转入口]\n    B -->|否| D[前往对应会话]";
        let light = render_mermaid_image(src, false).expect("light flowchart should render");
        let dark = render_mermaid_image(src, true).expect("dark flowchart should render");
        assert!(light.width > 50. && light.height > 30.);
        assert!(dark.width > 50. && dark.height > 30.);
    }

    struct DiagramPreview {
        block: BlockNode,
        context: RenderContext,
    }

    impl Render for DiagramPreview {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let block = self.block.clone();
            let context = self.context.clone();
            div().w(px(360.)).h(px(280.)).overflow_hidden().child(
                list(
                    ListState::new(1, ListAlignment::Top, px(0.)),
                    move |_, window, cx| {
                        block.render(
                            0,
                            FlowPosition::at(&[&block], 0, true),
                            &context,
                            window,
                            cx,
                        )
                    },
                )
                .size_full(),
            )
        }
    }

    #[gpui::test]
    fn flowchart_block_renders_inside_markdown_preview(cx: &mut TestAppContext) {
        cx.update(gpui::base::init);
        let ext = Arc::new(extensions());
        let md =
            "```mermaid\nflowchart TD\n    A[需求确认] --> B[实现方案]\n    B --> C[单元测试]\n```";
        let mut blocks = parse_markdown(md, ext.clone()).unwrap();
        assert_eq!(blocks.len(), 1);
        let block = blocks.remove(0);
        assert!(matches!(block, BlockNode::Custom { .. }));

        let (_, visual) = cx.add_window_view(|_, cx| DiagramPreview {
            block,
            context: RenderContext::from_app(cx)
                .with_markdown_extensions(ext)
                .with_body_font_size(px(14.)),
        });
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }
}
