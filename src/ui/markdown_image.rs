use super::acp_chat::{ImagePreview, ImagePreviewItem, ImageSaveSource, append_save_menu_items};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::{
    component::{
        menu::{ContextMenuExt, PopupMenuItem},
        text::{
            MarkdownExtensions, MarkdownNode, MarkdownParseContext, TextView, markdown_ast::Node,
        },
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use image::{
    AnimationDecoder, DynamicImage, Frame, ImageFormat, ImageReader, Limits,
    codecs::gif::GifDecoder, imageops::FilterType,
};
use percent_encoding::percent_decode_str;
use std::{
    collections::HashMap,
    fs::File,
    io::{Cursor, Read},
    path::{Component, Path, PathBuf, Prefix},
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use url::Url;
use yi_session::i18n::t;

const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_IMAGE_EDGE: u32 = 2048;
const MAX_CACHED_IMAGES: usize = 128;
const MAX_GIF_FRAMES: usize = 120;
const MAX_DISPLAY_HEIGHT: f32 = 460.0;
const FAILED_RETRY_COOLDOWN: Duration = Duration::from_secs(3);
const IMAGE_BLOCK_NODE_NAME: &str = "markdown-image";

static CACHE_TICK: AtomicU64 = AtomicU64::new(1);

pub(super) type PreviewCallback =
    Arc<dyn Fn(ImagePreview, &mut Window, &mut App) + Send + Sync + 'static>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum ImageTarget {
    Local(PathBuf),
    Remote(String),
    DataUrl(String),
}

impl ImageTarget {
    pub(super) fn resolve(raw: &str, base_dir: Option<&Path>) -> Result<Self, String> {
        resolve_target(raw, base_dir, user_home_dir().as_deref(), cfg!(windows))
    }

    fn for_message(raw: &str, base_dir: Option<&Path>, remote: bool) -> Result<Self, String> {
        if !remote {
            return Self::resolve(raw, base_dir);
        }
        // A host path may also exist on this computer. Never probe it on the client.
        let uri = raw.trim();
        if uri
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
        {
            return Ok(Self::DataUrl(uri.to_owned()));
        }
        if let Ok(url) = Url::parse(uri)
            && matches!(url.scheme(), "http" | "https")
        {
            return Ok(Self::Remote(url.to_string()));
        }
        Err(t("Image is on the host computer", "图片保存在主机上").to_owned())
    }

    fn display_label(&self) -> String {
        match self {
            Self::Local(path) => path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| path.display().to_string()),
            Self::Remote(url) => Url::parse(url)
                .ok()
                .and_then(|parsed| {
                    parsed
                        .path_segments()
                        .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
                        .map(ToOwned::to_owned)
                })
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| url.clone()),
            Self::DataUrl(_) => t("Embedded image", "内嵌图片").to_owned(),
        }
    }
}

struct MarkdownImageBlock {
    url: String,
    alt: String,
    title: Option<String>,
    offset: usize,
}

struct RenderedMarkdownImage {
    image: Arc<RenderImage>,
    /// Original intrinsic dimensions in pixels (or logical units for SVG).
    orig_width: u32,
    orig_height: u32,
    /// Display width/height before DPI adjustment (for bitmaps: pixels; for SVG: logical px).
    display_width: f32,
    display_height: f32,
    is_logical_size: bool,
    save_source: ImageSaveSource,
}

#[derive(Clone)]
enum CacheEntry {
    Pending,
    Ready {
        image: Arc<RenderedMarkdownImage>,
        last_used: u64,
    },
    Failed {
        reason: String,
        at: Instant,
        last_used: u64,
    },
}

static IMAGE_CACHE: LazyLock<Mutex<HashMap<ImageTarget, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) struct ImageNotifier;

struct ImageNotifierGlobal(Entity<ImageNotifier>);
impl Global for ImageNotifierGlobal {}

pub(super) fn notifier(cx: &mut App) -> Entity<ImageNotifier> {
    if let Some(global) = cx.try_global::<ImageNotifierGlobal>() {
        return global.0.clone();
    }
    let entity = cx.new(|_| ImageNotifier);
    cx.set_global(ImageNotifierGlobal(entity.clone()));
    entity
}

pub(super) fn contains_markdown_image(text: &str) -> bool {
    text.contains("![") || text.contains("<img") || text.contains("<IMG")
}

pub(super) fn register(extensions: MarkdownExtensions) -> MarkdownExtensions {
    extensions
        .block_parser(parse_image_block)
        .block_renderer(IMAGE_BLOCK_NODE_NAME, |node, window, cx| {
            render_image_block(node, None, false, None, window, cx)
        })
}

pub(super) fn attach_text_view(
    view: TextView,
    base_dir: Option<PathBuf>,
    on_preview: Option<PreviewCallback>,
) -> TextView {
    attach_images(view, base_dir, false, on_preview)
}

pub(super) fn attach_remote_text_view(
    view: TextView,
    on_preview: Option<PreviewCallback>,
) -> TextView {
    let view = view.link(|link, _| {
        let url = Url::parse(&link.url).ok()?;
        matches!(url.scheme(), "http" | "https").then(|| link.clone())
    });
    attach_images(view, None, true, on_preview)
}

fn attach_images(
    view: TextView,
    base_dir: Option<PathBuf>,
    remote: bool,
    on_preview: Option<PreviewCallback>,
) -> TextView {
    let block_base = base_dir.clone();
    let inline_base = base_dir.clone();
    let diagram_base = base_dir;
    let diagram_preview = on_preview.clone();
    super::diagram::attach_text_view(
        view.markdown_block_renderer(IMAGE_BLOCK_NODE_NAME, move |node, window, cx| {
            render_image_block(
                node,
                block_base.as_deref(),
                remote,
                on_preview.clone(),
                window,
                cx,
            )
        })
        .image_source(move |uri| inline_image_source(uri, inline_base.as_deref(), remote)),
        diagram_base,
        diagram_preview,
    )
}

fn parse_image_block(node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let Node::Paragraph(paragraph) = node else {
        return None;
    };
    let mut found = None;
    for child in &paragraph.children {
        match child {
            Node::Image(img) if found.is_none() => found = Some(img),
            Node::Text(text) if text.value.trim().is_empty() => {}
            _ => return None,
        }
    }
    let img = found?;
    let url = img.url.trim();
    if url.is_empty() {
        return None;
    }
    let source = cx
        .node_source(node)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("![{}]({url})", img.alt));
    let offset = node.position().map(|pos| pos.start.offset).unwrap_or(0);
    Some(
        MarkdownNode::new(
            IMAGE_BLOCK_NODE_NAME,
            MarkdownImageBlock {
                url: url.to_owned(),
                alt: img.alt.clone(),
                title: img.title.clone(),
                offset,
            },
        )
        .text(source.clone())
        .markdown(source),
    )
}

fn inline_image_source(uri: &SharedUri, base_dir: Option<&Path>, remote: bool) -> ImageSource {
    let target = match ImageTarget::for_message(uri.as_ref(), base_dir, remote) {
        Ok(target) => target,
        Err(reason) => {
            let reason = Arc::new(anyhow::anyhow!(reason));
            return ImageSource::from(move |_: &mut Window, _: &mut App| {
                Some(Err(ImageCacheError::Other(reason.clone())))
            });
        }
    };
    ImageSource::from(
        move |_: &mut Window, cx: &mut App| match lookup_or_schedule(&target, cx) {
            LookupState::Ready(rendered) => Some(Ok(rendered.image.clone())),
            LookupState::Pending => None,
            LookupState::Failed(reason) => Some(Err(ImageCacheError::Other(Arc::new(
                anyhow::anyhow!(reason),
            )))),
        },
    )
}

enum LookupState {
    Ready(Arc<RenderedMarkdownImage>),
    Pending,
    Failed(String),
}

fn next_cache_tick() -> u64 {
    CACHE_TICK.fetch_add(1, Ordering::Relaxed)
}

fn store_cache_entry(target: ImageTarget, entry: CacheEntry) {
    if let Ok(mut cache) = IMAGE_CACHE.lock() {
        if !cache.contains_key(&target) && cache.len() >= MAX_CACHED_IMAGES {
            let oldest = cache
                .iter()
                .filter_map(|(k, v)| match v {
                    CacheEntry::Ready { last_used, .. } | CacheEntry::Failed { last_used, .. } => {
                        Some((k.clone(), *last_used))
                    }
                    CacheEntry::Pending => None,
                })
                .min_by_key(|(_, tick)| *tick)
                .map(|(k, _)| k);
            if let Some(evict_key) = oldest {
                cache.remove(&evict_key);
            }
        }
        cache.insert(target, entry);
    }
}

fn lookup_or_schedule(target: &ImageTarget, cx: &mut App) -> LookupState {
    let now = Instant::now();
    let should_spawn = {
        let Ok(mut cache) = IMAGE_CACHE.lock() else {
            return LookupState::Failed(t("Image cache unavailable", "图片缓存不可用").to_owned());
        };
        match cache.get_mut(target) {
            Some(CacheEntry::Ready { image, last_used }) => {
                *last_used = next_cache_tick();
                return LookupState::Ready(image.clone());
            }
            Some(CacheEntry::Pending) => return LookupState::Pending,
            Some(CacheEntry::Failed {
                reason,
                at,
                last_used,
            }) if now.duration_since(*at) < FAILED_RETRY_COOLDOWN => {
                *last_used = next_cache_tick();
                return LookupState::Failed(reason.clone());
            }
            _ => {
                cache.insert(target.clone(), CacheEntry::Pending);
                true
            }
        }
    };

    if should_spawn {
        let load_key = target.clone();
        cx.spawn(async move |cx| {
            let bg_target = load_key.clone();
            let result = cx
                .background_executor()
                .spawn(async move { load_target(&bg_target) })
                .await;
            let entry = match result {
                Ok(rendered) => CacheEntry::Ready {
                    image: Arc::new(rendered),
                    last_used: next_cache_tick(),
                },
                Err(reason) => CacheEntry::Failed {
                    reason,
                    at: Instant::now(),
                    last_used: next_cache_tick(),
                },
            };
            store_cache_entry(load_key, entry);
            cx.update(|cx| {
                if let Some(global) = cx.try_global::<ImageNotifierGlobal>() {
                    let entity = global.0.clone();
                    entity.update(cx, |_, cx| cx.notify());
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }

    LookupState::Pending
}

fn render_image_block(
    node: &MarkdownNode,
    base_dir: Option<&Path>,
    remote: bool,
    on_preview: Option<PreviewCallback>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(block) = node.data::<MarkdownImageBlock>() else {
        return node.as_text().to_owned().into_any_element();
    };
    let (card_bg, border_color, hover_border, muted_fg, fg) =
        if let Some(theme) = cx.try_global::<gpui::component::theme::Theme>() {
            let dark = theme.is_dark();
            let card_bg = if dark {
                theme.secondary.opacity(0.45)
            } else {
                theme.secondary.opacity(0.55)
            };
            (
                card_bg,
                theme.border,
                theme.ring,
                theme.muted_foreground,
                theme.foreground,
            )
        } else {
            (
                hsla(0., 0., 0.96, 0.55),
                hsla(0., 0., 0.85, 1.),
                hsla(0.6, 0.7, 0.55, 1.),
                hsla(0., 0., 0.45, 1.),
                hsla(0., 0., 0.15, 1.),
            )
        };

    let target = match ImageTarget::for_message(&block.url, base_dir, remote) {
        Ok(target) => target,
        Err(reason) => {
            let label = non_empty_label(&block.alt, block.title.as_deref(), &block.url);
            return image_error_card(label, &reason, card_bg, border_color, muted_fg, fg);
        }
    };

    let fallback_label = target.display_label();
    let label = non_empty_label(&block.alt, block.title.as_deref(), &fallback_label);
    match lookup_or_schedule(&target, cx) {
        LookupState::Ready(rendered) => {
            let scale_factor = if rendered.is_logical_size {
                1.0
            } else {
                window.scale_factor().max(1.0)
            };
            let logical_w = (rendered.display_width / scale_factor).max(1.0);
            let logical_h = (rendered.display_height / scale_factor).max(1.0);
            let height_scale = if logical_h > MAX_DISPLAY_HEIGHT {
                MAX_DISPLAY_HEIGHT / logical_h
            } else {
                1.0
            };
            let draw_w = (logical_w * height_scale).max(1.0);
            let draw_h = (logical_h * height_scale).max(1.0);
            let aspect = draw_w / draw_h;

            // Paint the rounded image, card backdrop, and 1px border on the exact same
            // element bounds so GPUI's quad SDF and polychrome sprite SDF share identical
            // corners and edges without rectangular overflow bleed or subpixel border gaps.
            // The outer sizing wrapper owns `w + max_w_full + aspect_ratio` so narrow
            // panes shrink height proportionally instead of triggering Img's auto-height
            // pixel lock and letterboxing.
            let offset = block.offset;
            let mut image_el = img(rendered.image.clone())
                .id(SharedString::from(format!(
                    "md-img-{}-{}",
                    block.offset, block.url
                )))
                .debug_selector(move || format!("md-img-el-{offset}"))
                .size_full()
                .rounded(px(10.))
                .border_1()
                .border_color(border_color)
                .bg(card_bg)
                .object_fit(ObjectFit::Cover);

            let save_source = rendered.save_source.clone();
            let menu_save_source = save_source.clone();
            let menu_title = label.to_owned();
            let menu_dir = base_dir.map(Path::to_path_buf);
            let menu_preview_cb = on_preview.clone();
            let menu_preview_image = rendered.image.clone();
            let menu_preview_dims = Some((rendered.orig_width, rendered.orig_height));

            if let Some(preview_cb) = on_preview {
                let preview_image = rendered.image.clone();
                let preview_title = label.to_owned();
                let preview_dims = Some((rendered.orig_width, rendered.orig_height));
                image_el = image_el
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .tooltip(|w, cx| {
                        Tooltip::new(t("Click to view full image", "点击查看大图")).build(w, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        gpui::base::TextSelection::end(window, cx);
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        gpui::base::TextSelection::end(window, cx);
                        cx.stop_propagation();
                        let preview = ImagePreview::new(
                            vec![
                                ImagePreviewItem::new(
                                    preview_image.clone(),
                                    preview_title.clone(),
                                    preview_dims,
                                )
                                .with_save_source(save_source.clone()),
                            ],
                            0,
                        );
                        preview_cb(preview, window, cx);
                    });
            }

            let frame = div()
                .debug_selector(move || format!("md-img-frame-{offset}"))
                .w(px(draw_w))
                .max_w_full()
                .aspect_ratio(aspect)
                .child(image_el)
                .context_menu(move |mut menu, _, _| {
                    if let Some(preview_cb) = menu_preview_cb.clone() {
                        let preview_image = menu_preview_image.clone();
                        let preview_title = menu_title.clone();
                        let preview_save = menu_save_source.clone();
                        menu = menu
                            .item(
                                PopupMenuItem::new(t("View Full Image", "查看大图"))
                                    .icon(gpui::assets::IconName::Maximize)
                                    .on_click(move |_, window, cx| {
                                        let preview = ImagePreview::new(
                                            vec![
                                                ImagePreviewItem::new(
                                                    preview_image.clone(),
                                                    preview_title.clone(),
                                                    menu_preview_dims,
                                                )
                                                .with_save_source(preview_save.clone()),
                                            ],
                                            0,
                                        );
                                        preview_cb(preview, window, cx);
                                    }),
                            )
                            .separator();
                    }
                    append_save_menu_items(
                        menu,
                        menu_save_source.clone(),
                        menu_title.clone(),
                        menu_dir.clone(),
                    )
                });

            div().w_full().my_2().flex().child(frame).into_any_element()
        }
        LookupState::Pending => image_loading_card(card_bg, border_color, muted_fg),
        LookupState::Failed(reason) => {
            image_error_card(label, &reason, card_bg, border_color, muted_fg, fg)
        }
    }
}

fn non_empty_label<'a>(alt: &'a str, title: Option<&'a str>, fallback: &'a str) -> &'a str {
    let alt = alt.trim();
    if !alt.is_empty() {
        return alt;
    }
    if let Some(title) = title.map(str::trim).filter(|s| !s.is_empty()) {
        return title;
    }
    fallback
}

fn image_loading_card(card_bg: Hsla, border_color: Hsla, muted_fg: Hsla) -> AnyElement {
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
        .child(t("Loading image...", "正在加载图片…"))
        .into_any_element()
}

fn image_error_card(
    label: &str,
    reason: &str,
    card_bg: Hsla,
    border_color: Hsla,
    muted_fg: Hsla,
    fg: Hsla,
) -> AnyElement {
    div()
        .w_full()
        .my_2()
        .px_3()
        .py_2()
        .rounded(px(10.))
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .flex()
        .items_center()
        .gap_2()
        .text_xs()
        .child(
            div()
                .flex_shrink_0()
                .text_color(muted_fg)
                .child(t("Unable to display image", "图片无法显示")),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(fg.opacity(0.85))
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(muted_fg)
                .child(format!("· {reason}")),
        )
        .into_any_element()
}

fn user_home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(home));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(profile));
    }
    let drive = std::env::var_os("HOMEDRIVE").filter(|value| !value.is_empty())?;
    let path = std::env::var_os("HOMEPATH").filter(|value| !value.is_empty())?;
    let mut full = drive;
    full.push(path);
    Some(PathBuf::from(full))
}

fn is_windows_drive_path(text: &str) -> bool {
    matches!(
        text.as_bytes(),
        [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic()
    )
}

fn is_windows_drive_relative(text: &str) -> bool {
    matches!(
        text.as_bytes(),
        [letter, b':', rest @ ..]
            if letter.is_ascii_alphabetic()
                && !matches!(rest.first(), Some(b'/' | b'\\'))
    )
}

fn is_windows_device_path(text: &str) -> bool {
    text.starts_with(r"\\.\") || text.starts_with(r"//./")
}

fn has_uri_scheme(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && scheme.len() > 1
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
}

fn strip_query_and_fragment(text: &str) -> &str {
    let end = text.find(['?', '#']).unwrap_or(text.len());
    &text[..end]
}

fn resolve_target(
    raw: &str,
    base_dir: Option<&Path>,
    home_dir: Option<&Path>,
    is_windows: bool,
) -> Result<ImageTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(t("Image URL is empty", "图片地址为空").to_owned());
    }
    if trimmed.contains('\0') {
        return Err(t("Invalid image path", "图片路径无效").to_owned());
    }
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return Ok(ImageTarget::DataUrl(trimmed.to_owned()));
    }
    if let Ok(url) = Url::parse(trimmed) {
        match url.scheme() {
            "http" | "https" => return Ok(ImageTarget::Remote(url.to_string())),
            "file" => {
                let path = url.to_file_path().map_err(|_| {
                    t(
                        "Unable to resolve file:// image path",
                        "无法解析 file:// 图片路径",
                    )
                    .to_owned()
                })?;
                return validate_local_path(path, is_windows);
            }
            _ => {}
        }
    }
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        let encoded = trimmed.replace(' ', "%20");
        let path = Url::parse(&encoded)
            .ok()
            .and_then(|url| url.to_file_path().ok())
            .ok_or_else(|| {
                t(
                    "Unable to resolve file:// image path",
                    "无法解析 file:// 图片路径",
                )
                .to_owned()
            })?;
        return validate_local_path(path, is_windows);
    }

    if is_windows_device_path(trimmed) {
        return Err(t("Device paths are not supported", "不支持设备路径").to_owned());
    }
    if has_uri_scheme(trimmed) {
        return Err(t("Unsupported image protocol", "不支持的图片协议").to_owned());
    }

    let unslashed = trimmed
        .strip_prefix('/')
        .filter(|rest| is_windows_drive_path(rest))
        .unwrap_or(trimmed);

    if is_windows_drive_path(unslashed) {
        if !is_windows {
            return Err(t("Path is a local Windows path", "该路径为 Windows 本地路径").to_owned());
        }
        return resolve_local_candidates(unslashed, None, is_windows);
    }
    if is_windows_drive_relative(unslashed) {
        return Err(t(
            "Incomplete drive path is not supported",
            "不支持不完整的盘符路径",
        )
        .to_owned());
    }

    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix(r"~\"))
    {
        let home = home_dir
            .ok_or_else(|| t("Unable to locate home directory", "无法定位用户主目录").to_owned())?;
        return resolve_local_candidates(rest, Some(home), is_windows);
    }

    resolve_local_candidates(trimmed, base_dir, is_windows)
}

fn resolve_local_candidates(
    raw: &str,
    base_dir: Option<&Path>,
    is_windows: bool,
) -> Result<ImageTarget, String> {
    let direct = build_candidate_path(raw, base_dir, is_windows)?;
    if direct.is_file() {
        return validate_local_path(direct, is_windows);
    }
    let stripped = strip_query_and_fragment(raw);
    let decoded = percent_decode_str(stripped)
        .decode_utf8()
        .map(|cow| cow.into_owned())
        .unwrap_or_else(|_| stripped.to_owned());
    if decoded != raw {
        let alt = build_candidate_path(&decoded, base_dir, is_windows)?;
        if alt.is_file() || !raw.contains('%') {
            return validate_local_path(alt, is_windows);
        }
        // Prefer decoded path when raw contained percent-escapes like `%20`.
        return validate_local_path(alt, is_windows);
    }
    validate_local_path(direct, is_windows)
}

fn build_candidate_path(
    raw: &str,
    base_dir: Option<&Path>,
    is_windows: bool,
) -> Result<PathBuf, String> {
    let path = PathBuf::from(raw);
    let is_abs = if is_windows {
        is_windows_drive_path(raw) || raw.starts_with(r"\\") || path.is_absolute()
    } else {
        raw.starts_with('/')
    };
    if is_abs {
        Ok(path)
    } else {
        let base = base_dir.ok_or_else(|| {
            t(
                "Unable to resolve relative image path",
                "无法解析相对图片路径",
            )
            .to_owned()
        })?;
        Ok(base.join(path))
    }
}

fn validate_local_path(path: PathBuf, is_windows: bool) -> Result<ImageTarget, String> {
    if path.as_os_str().is_empty() {
        return Err(t("Image path is empty", "图片路径为空").to_owned());
    }
    if is_windows {
        let mut components = path.components();
        if let Some(Component::Prefix(prefix)) = components.next()
            && !matches!(
                prefix.kind(),
                Prefix::Disk(_)
                    | Prefix::VerbatimDisk(_)
                    | Prefix::UNC(..)
                    | Prefix::VerbatimUNC(..)
            )
        {
            return Err(t("Unsupported image path", "不支持的图片路径").to_owned());
        }
    }
    Ok(ImageTarget::Local(path))
}

fn load_target(target: &ImageTarget) -> Result<RenderedMarkdownImage, String> {
    match target {
        ImageTarget::Local(path) => load_local_image(path),
        ImageTarget::DataUrl(url) => load_data_url_image(url),
        ImageTarget::Remote(url) => load_remote_image(url),
    }
}

fn load_local_image(path: &Path) -> Result<RenderedMarkdownImage, String> {
    if !path.is_file() {
        return Err(t("File not found", "文件不存在").to_owned());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| t("Unable to read file", "无法读取文件").to_owned())?
        .take((MAX_IMAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| t("Failed to read image", "读取图片失败").to_owned())?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(t("Image exceeds 20 MiB", "图片超过 20 MiB").to_owned());
    }
    let mut rendered = decode_image_bytes(&bytes, Some(path), None)?;
    rendered.save_source = ImageSaveSource::FilePath(path.to_path_buf());
    Ok(rendered)
}

fn load_data_url_image(url: &str) -> Result<RenderedMarkdownImage, String> {
    let rest = url
        .get(5..)
        .ok_or_else(|| t("Invalid data URL", "无效的 data URL").to_owned())?;
    let (meta, payload) = rest
        .split_once(',')
        .ok_or_else(|| t("Invalid data URL", "无效的 data URL").to_owned())?;
    let mut is_base64 = false;
    let mut mime = None;
    for (idx, part) in meta.split(';').enumerate() {
        let part = part.trim();
        if idx == 0 && !part.is_empty() {
            mime = Some(part.to_ascii_lowercase());
        } else if part.eq_ignore_ascii_case("base64") {
            is_base64 = true;
        }
    }
    let mime = mime.ok_or_else(|| t("Missing image MIME type", "缺少图片 MIME 类型").to_owned())?;
    if !mime.starts_with("image/") {
        return Err(t("Not an image data URL", "非图片 data URL").to_owned());
    }
    let bytes = if is_base64 {
        let compact: String = payload
            .chars()
            .filter(|ch| !ch.is_ascii_whitespace())
            .collect();
        STANDARD
            .decode(compact.as_bytes())
            .map_err(|_| t("Failed to decode base64 image", "图片 base64 解码失败").to_owned())?
    } else {
        percent_decode_str(payload).collect::<Vec<u8>>()
    };
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(t("Image exceeds 20 MiB", "图片超过 20 MiB").to_owned());
    }
    decode_image_bytes(&bytes, None, Some(&mime))
}

fn load_remote_image(url: &str) -> Result<RenderedMarkdownImage, String> {
    let mut cmd = remote_curl_command()?;
    cmd.arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| t("Unable to start network download", "无法启动网络下载").to_owned())?;
    let mut bytes = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout
            .by_ref()
            .take((MAX_IMAGE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| t("Failed to download image", "下载图片失败").to_owned())?;
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return Err(t("Image exceeds 20 MiB", "图片超过 20 MiB").to_owned());
    }
    let status = child
        .wait()
        .map_err(|_| t("Failed to download image", "下载图片失败").to_owned())?;
    if !status.success() || bytes.is_empty() {
        return Err(t("Network load failed", "网络加载失败").to_owned());
    }
    let url_path = Url::parse(url)
        .ok()
        .map(|parsed| PathBuf::from(parsed.path()));
    decode_image_bytes(&bytes, url_path.as_deref(), None)
}

fn remote_curl_command() -> Result<std::process::Command, String> {
    #[cfg(target_os = "macos")]
    let mut command = crate::command::command(Path::new("/usr/bin/curl"));
    #[cfg(windows)]
    let mut command = {
        let system = std::env::var_os("SystemRoot")
            .ok_or_else(|| t("Unable to locate system directory", "无法定位系统目录").to_owned())?;
        crate::command::command(&PathBuf::from(system).join("System32/curl.exe"))
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = crate::command::command(Path::new("curl"));

    command.args([
        "--disable",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--connect-timeout",
        "8",
        "--max-time",
        "20",
        "--max-redirs",
        "5",
        "--max-filesize",
        "20971520",
        "--fail",
        "--silent",
        "--location",
    ]);
    Ok(command)
}

fn looks_like_svg(bytes: &[u8], path: Option<&Path>, mime: Option<&str>) -> bool {
    if mime.is_some_and(|m| m.eq_ignore_ascii_case("image/svg+xml")) {
        return true;
    }
    if path
        .and_then(|p| p.extension())
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
    {
        return true;
    }
    let prefix = std::str::from_utf8(&bytes[..bytes.len().min(512)]).unwrap_or("");
    let trimmed = prefix.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
}

fn extension_for_format(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::WebP => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        ImageFormat::Ico => "ico",
        _ => "png",
    }
}

fn decode_image_bytes(
    bytes: &[u8],
    path: Option<&Path>,
    mime: Option<&str>,
) -> Result<RenderedMarkdownImage, String> {
    if looks_like_svg(bytes, path, mime) {
        let (image, logical_w, logical_h) = crate::file_preview::render_svg_sized(bytes, 2.0)
            .map_err(|_| t("Failed to decode SVG", "SVG 解码失败").to_owned())?;
        return Ok(RenderedMarkdownImage {
            image,
            orig_width: logical_w.round().max(1.0) as u32,
            orig_height: logical_h.round().max(1.0) as u32,
            display_width: logical_w,
            display_height: logical_h,
            is_logical_size: true,
            save_source: ImageSaveSource::Raw {
                bytes: Arc::from(bytes.to_vec()),
                extension: "svg".to_owned(),
            },
        });
    }

    let format = image::guess_format(bytes)
        .ok()
        .or_else(|| mime.and_then(format_from_mime))
        .or_else(|| path.and_then(|p| ImageFormat::from_path(p).ok()))
        .ok_or_else(|| t("Unsupported image format", "不支持的图片格式").to_owned())?;

    let save_source = ImageSaveSource::Raw {
        bytes: Arc::from(bytes.to_vec()),
        extension: extension_for_format(format).to_owned(),
    };

    if format == ImageFormat::Gif
        && let Ok(rendered) = decode_gif_frames(bytes, save_source.clone())
    {
        return Ok(rendered);
    }

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|_| t("Failed to decode image", "图片解码失败").to_owned())?;
    let orig_width = decoded.width().max(1);
    let orig_height = decoded.height().max(1);
    let render = render_dynamic_image(decoded);
    Ok(RenderedMarkdownImage {
        image: render,
        orig_width,
        orig_height,
        display_width: orig_width as f32,
        display_height: orig_height as f32,
        is_logical_size: false,
        save_source,
    })
}

fn format_from_mime(mime: &str) -> Option<ImageFormat> {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(ImageFormat::Jpeg),
        "image/webp" => Some(ImageFormat::WebP),
        "image/gif" => Some(ImageFormat::Gif),
        "image/bmp" => Some(ImageFormat::Bmp),
        "image/tiff" => Some(ImageFormat::Tiff),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some(ImageFormat::Ico),
        _ => None,
    }
}

fn decode_gif_frames(
    bytes: &[u8],
    save_source: ImageSaveSource,
) -> Result<RenderedMarkdownImage, String> {
    let decoder = GifDecoder::new(Cursor::new(bytes))
        .map_err(|_| t("Failed to decode GIF", "GIF 解码失败").to_owned())?;
    let mut frames = Vec::new();
    let mut orig_width = 0u32;
    let mut orig_height = 0u32;
    for frame in decoder.into_frames().take(MAX_GIF_FRAMES) {
        let frame =
            frame.map_err(|_| t("Failed to decode GIF frame", "GIF 帧解码失败").to_owned())?;
        let delay = frame.delay();
        let left = frame.left();
        let top = frame.top();
        let mut rgba = frame.into_buffer();
        if orig_width == 0 {
            orig_width = rgba.width().max(1);
            orig_height = rgba.height().max(1);
        }
        if rgba.width() > MAX_IMAGE_EDGE || rgba.height() > MAX_IMAGE_EDGE {
            rgba = DynamicImage::ImageRgba8(rgba)
                .resize(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, FilterType::CatmullRom)
                .into_rgba8();
        }
        for pixel in rgba.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        frames.push(Frame::from_parts(rgba, left, top, delay));
    }
    if frames.is_empty() {
        return Err(t("GIF has no valid frames", "GIF 无有效帧").to_owned());
    }
    Ok(RenderedMarkdownImage {
        image: Arc::new(RenderImage::new(frames)),
        orig_width,
        orig_height,
        display_width: orig_width as f32,
        display_height: orig_height as f32,
        is_logical_size: false,
        save_source,
    })
}

fn render_dynamic_image(image: DynamicImage) -> Arc<RenderImage> {
    let mut bgra = if image.width() > MAX_IMAGE_EDGE || image.height() > MAX_IMAGE_EDGE {
        image
            .resize(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, FilterType::CatmullRom)
            .into_rgba8()
    } else {
        image.into_rgba8()
    };
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(bgra)]))
}

#[cfg(test)]
mod tests {
    use super::{IMAGE_BLOCK_NODE_NAME, ImageTarget, load_target, resolve_target};
    use image::{DynamicImage, ImageFormat};
    use std::path::{Path, PathBuf};

    #[test]
    fn resolves_windows_and_macos_image_targets() {
        let win_root = Path::new(r"D:\code\yi-code");
        assert_eq!(
            resolve_target(
                "D:/code/yi-code/.local/mac-titlebar-aligned.png",
                Some(win_root),
                Some(Path::new(r"C:\Users\alice")),
                true,
            ),
            Ok(ImageTarget::Local(PathBuf::from(
                "D:/code/yi-code/.local/mac-titlebar-aligned.png"
            )))
        );
        assert_eq!(
            resolve_target(
                "/D:/code/yi-code/.local/mac-titlebar-aligned.png",
                Some(win_root),
                None,
                true,
            ),
            Ok(ImageTarget::Local(PathBuf::from(
                "D:/code/yi-code/.local/mac-titlebar-aligned.png"
            )))
        );
        assert_eq!(
            resolve_target("./assets/shot.png", Some(win_root), None, true,),
            Ok(ImageTarget::Local(win_root.join("./assets/shot.png")))
        );

        let mac_root = Path::new("/Users/alice/yi-code");
        let mac_home = Path::new("/Users/alice");
        assert_eq!(
            resolve_target(
                "/Users/alice/Desktop/screen.png",
                Some(mac_root),
                Some(mac_home),
                false,
            ),
            Ok(ImageTarget::Local(PathBuf::from(
                "/Users/alice/Desktop/screen.png"
            )))
        );
        assert_eq!(
            resolve_target(
                "~/Desktop/shot%201.png",
                Some(mac_root),
                Some(mac_home),
                false,
            ),
            Ok(ImageTarget::Local(mac_home.join("Desktop/shot 1.png")))
        );
        assert_eq!(
            resolve_target("images/demo.png", Some(mac_root), Some(mac_home), false,),
            Ok(ImageTarget::Local(mac_root.join("images/demo.png")))
        );
        // Windows path on macOS should not be joined under macOS worktree.
        assert!(
            resolve_target(
                "D:/code/yi-code/.local/mac-titlebar-aligned.png",
                Some(mac_root),
                Some(mac_home),
                false,
            )
            .is_err()
        );
    }

    #[test]
    fn resolves_remote_and_data_urls_and_rejects_unsafe_schemes() {
        for path in [
            "file:///D:/shot.png",
            "D:/shot.png",
            "/tmp/shot.png",
            "~/shot.png",
            "./shot.png",
        ] {
            assert!(ImageTarget::for_message(path, Some(Path::new(".")), true).is_err());
        }
        assert!(matches!(
            ImageTarget::for_message("https://example.com/image.png", None, true),
            Ok(ImageTarget::Remote(_))
        ));
        assert!(matches!(
            ImageTarget::for_message("data:image/png;base64,aA==", None, true),
            Ok(ImageTarget::DataUrl(_))
        ));
        assert_eq!(
            resolve_target("https://example.com/a.png?v=1", None, None, true),
            Ok(ImageTarget::Remote(
                "https://example.com/a.png?v=1".to_owned()
            ))
        );
        assert_eq!(
            resolve_target("http://10.2.126.135:8080/shot.webp", None, None, false),
            Ok(ImageTarget::Remote(
                "http://10.2.126.135:8080/shot.webp".to_owned()
            ))
        );
        assert!(matches!(
            resolve_target("data:image/png;base64,iVBORw0KGgo=", None, None, false),
            Ok(ImageTarget::DataUrl(_))
        ));
        for bad in [
            "",
            "javascript:alert(1)",
            "ftp://example.com/a.png",
            r"\\.\pipe\sample",
            "D:relative.png",
            "relative.png",
        ] {
            assert!(
                resolve_target(bad, None, None, true).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn decodes_local_png_and_data_url_svg() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample shot.png");
        let img = image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]));
        DynamicImage::ImageRgba8(img)
            .save_with_format(&file, ImageFormat::Png)
            .unwrap();

        let target = ImageTarget::resolve("sample%20shot.png", Some(dir.path())).unwrap();
        let loaded = load_target(&target).unwrap();
        assert_eq!((loaded.orig_width, loaded.orig_height), (4, 3));
        assert!(!loaded.is_logical_size);

        let svg_url = "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%2224%22%20height%3D%2212%22%3E%3Crect%20width%3D%2224%22%20height%3D%2212%22%20fill%3D%22red%22%2F%3E%3C%2Fsvg%3E";
        let svg_target = ImageTarget::resolve(svg_url, None).unwrap();
        let svg_loaded = load_target(&svg_target).unwrap();
        assert_eq!((svg_loaded.orig_width, svg_loaded.orig_height), (24, 12));
        assert!(svg_loaded.is_logical_size);
    }

    #[test]
    fn parses_standalone_markdown_image_as_custom_block() {
        let md = "前文\n\n![Mac 截图](D:/code/yi-code/.local/mac-titlebar-aligned.png)\n\n后文";
        let blocks =
            gpui::base::text::editor_host::parse_markdown(md, crate::ui::math::extensions().into())
                .unwrap();
        assert!(
            blocks
                .iter()
                .any(|block| matches!(block, gpui::base::text::editor_host::BlockNode::Custom { node, .. } if node.name() == IMAGE_BLOCK_NODE_NAME)),
            "standalone image paragraph should parse as custom block"
        );
    }

    #[gpui::test]
    fn renders_duplicate_standalone_and_inline_local_images(cx: &mut gpui::TestAppContext) {
        use gpui::{
            Context, Entity, Render, Window,
            component::text::{TextView, TextViewState},
            div,
            prelude::*,
            px,
        };

        cx.update(gpui::init);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("titlebar.png");
        let img = image::RgbaImage::from_pixel(32, 16, image::Rgba([40, 120, 220, 255]));
        DynamicImage::ImageRgba8(img)
            .save_with_format(&file, ImageFormat::Png)
            .unwrap();
        let file_str = file.to_string_lossy().replace('\\', "/");
        let md = format!(
            "![第一张]({file_str})\n\n![重复引用]({file_str})\n\n行内图 ![inline]({file_str}) 结束"
        );

        struct PreviewView {
            state: Entity<TextViewState>,
            base_dir: PathBuf,
        }

        impl Render for PreviewView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w(px(480.)).h(px(640.)).child(super::attach_text_view(
                    TextView::new(&self.state).markdown_extensions(crate::ui::math::extensions()),
                    Some(self.base_dir.clone()),
                    None,
                ))
            }
        }

        let base_dir = dir.path().to_path_buf();
        let (_, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|cx| TextViewState::markdown(&md, cx));
            PreviewView { state, base_dir }
        });
        cx.run_until_parked();
        cx.refresh().unwrap();
        cx.run_until_parked();

        let target = ImageTarget::resolve(&file_str, Some(dir.path())).unwrap();
        let cache = super::IMAGE_CACHE.lock().unwrap();
        assert!(matches!(
            cache.get(&target),
            Some(super::CacheEntry::Ready { .. })
        ));
    }

    #[gpui::test]
    fn clicking_markdown_image_and_moving_mouse_does_not_select_text(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            Context, Entity, Modifiers, MouseMoveEvent, Render, Window,
            base::{TextSelection, TextSelectionLayer},
            component::text::{TextView, TextViewState},
            div, point,
            prelude::*,
            px,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        cx.update(gpui::init);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("click-test.png");
        let img = image::RgbaImage::from_pixel(120, 80, image::Rgba([40, 120, 220, 255]));
        DynamicImage::ImageRgba8(img)
            .save_with_format(&file, ImageFormat::Png)
            .unwrap();
        let file_str = file.to_string_lossy().replace('\\', "/");
        let md = format!("上文文字\n\n![测试图]({file_str})\n\n下文文字内容用于验证不会选中");

        let opened = Arc::new(AtomicBool::new(false));
        let opened_cb = opened.clone();

        struct SelectionPreviewView {
            state: Entity<TextViewState>,
            base_dir: PathBuf,
            opened: Arc<AtomicBool>,
        }

        impl Render for SelectionPreviewView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let opened = self.opened.clone();
                div()
                    .w(px(480.))
                    .h(px(640.))
                    .child(TextSelectionLayer)
                    .child(super::attach_text_view(
                        TextView::new(&self.state)
                            .markdown_extensions(crate::ui::math::extensions())
                            .selectable(true),
                        Some(self.base_dir.clone()),
                        Some(Arc::new(move |_, _, _| {
                            opened.store(true, Ordering::SeqCst);
                        })),
                    ))
            }
        }

        let base_dir = dir.path().to_path_buf();
        let (_, cx) = cx.add_window_view(move |_, cx| {
            let state = cx.new(|cx| TextViewState::markdown(&md, cx));
            SelectionPreviewView {
                state,
                base_dir,
                opened: opened_cb,
            }
        });
        cx.run_until_parked();
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Click on the rendered image block (below first paragraph "上文文字").
        cx.simulate_click(point(px(40.), px(60.)), Modifiers::default());
        cx.simulate_event(MouseMoveEvent {
            position: point(px(180.), px(220.)),
            pressed_button: None,
            modifiers: Modifiers::default(),
        });
        cx.run_until_parked();

        assert!(
            opened.load(Ordering::SeqCst),
            "clicking image should open preview"
        );
        assert!(
            !cx.update(TextSelection::has_selection),
            "moving mouse after clicking image must not select text"
        );
    }

    #[gpui::test]
    fn markdown_image_clips_rounded_corners_matching_border_and_scales_proportionally(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            Context, Entity, Render, Window,
            component::text::{TextView, TextViewState},
            div,
            prelude::*,
            px,
        };

        cx.update(gpui::init);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("wide-border-test.png");
        // 600x300 (2:1) image rendered inside a 300px wide container -> must shrink to 300x150.
        let img = image::RgbaImage::from_pixel(600, 300, image::Rgba([60, 140, 220, 255]));
        DynamicImage::ImageRgba8(img)
            .save_with_format(&file, ImageFormat::Png)
            .unwrap();
        let file_str = file.to_string_lossy().replace('\\', "/");
        let md = format!("![宽图]({file_str})");

        struct NarrowView {
            state: Entity<TextViewState>,
            base_dir: PathBuf,
        }

        impl Render for NarrowView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w(px(300.)).h(px(400.)).child(super::attach_text_view(
                    TextView::new(&self.state).markdown_extensions(crate::ui::math::extensions()),
                    Some(self.base_dir.clone()),
                    None,
                ))
            }
        }

        let base_dir = dir.path().to_path_buf();
        let (_, cx) = cx.add_window_view(move |_, cx| {
            let state = cx.new(|cx| TextViewState::markdown(&md, cx));
            NarrowView { state, base_dir }
        });
        cx.run_until_parked();
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Verify frame and image bounds coincide and preserve the 2:1 aspect ratio
        // when clamped by a 300px wide container (no fixed-height letterboxing).
        let frame_bounds = cx
            .debug_bounds("md-img-frame-0")
            .expect("markdown image frame should render");
        let img_bounds = cx
            .debug_bounds("md-img-el-0")
            .expect("markdown image element should render");
        assert_eq!(img_bounds, frame_bounds);
        let width = f32::from(img_bounds.size.width);
        let height = f32::from(img_bounds.size.height);
        assert!(
            (width - 300.0).abs() < 1.0,
            "expected width clamped to 300px, got {:?}",
            img_bounds.size
        );
        let ratio = width / height;
        assert!(
            (ratio - 2.0).abs() < 0.05,
            "expected proportional 2:1 image bounds (~300x150), got {:?} (ratio {ratio})",
            img_bounds.size
        );
    }
}
