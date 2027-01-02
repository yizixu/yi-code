use super::composer::{decode_base64, encode_base64};
use super::*;
use crate::attachment::{Attachments, ContextAttachment, FileAttachment, ImageAttachment};
use anyhow::{Context as _, Result, anyhow, ensure};
use gpui::{
    ClipboardEntry, ClipboardItem, ImageFormat as GpuiImageFormat, RenderImage,
    component::menu::ContextMenuExt,
};
use image::{DynamicImage, Frame, ImageDecoder, ImageFormat, codecs::bmp::BmpDecoder};
use std::{
    fs::File,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempDir;
use uuid::Uuid;
use yi_engine::attachment::{
    MAX_FILE_BYTES, PreparedAttachment, check_count, decode, image_limits, prepare_image,
    prepare_path, resize_image,
};

const MAX_BITMAP_BYTES: usize = 128 * 1024 * 1024;

pub(super) struct DraftAttachment {
    pub(super) id: Uuid,
    pub(super) kind: DraftKind,
}

#[derive(Clone)]
pub(super) enum DraftOwner {
    Chat(String),
    Group(Uuid),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ImageSaveFormat {
    Original,
    Png,
    Svg,
}

#[derive(Clone)]
pub(in crate::ui) enum ImageSaveSource {
    /// Original encoded file bytes (PNG/JPEG/WebP/GIF/SVG/etc.) with normalized extension.
    Raw { bytes: Arc<[u8]>, extension: String },
    /// Local image file on disk (preserves lossless original bytes without duplicating RAM).
    FilePath(PathBuf),
    /// Mermaid diagram: exports crisp opaque-background PNG or vector SVG.
    Mermaid {
        source: String,
        dark: bool,
        fallback_svg: Arc<str>,
    },
    /// Fallback: encode directly from an in-memory GPUI `RenderImage` (BGRA8).
    Render(Arc<RenderImage>),
}

impl ImageSaveSource {
    pub(in crate::ui) fn supports_svg_export(&self) -> bool {
        match self {
            Self::Mermaid { .. } => true,
            Self::Raw { extension, .. } => extension.eq_ignore_ascii_case("svg"),
            Self::FilePath(path) => path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("svg")),
            Self::Render(_) => false,
        }
    }

    pub(in crate::ui) fn default_format(&self) -> ImageSaveFormat {
        match self {
            Self::Mermaid { .. } | Self::Render(_) => ImageSaveFormat::Png,
            Self::Raw { .. } | Self::FilePath(_) => ImageSaveFormat::Original,
        }
    }

    pub(in crate::ui) fn default_extension(&self, format: ImageSaveFormat) -> String {
        match format {
            ImageSaveFormat::Svg => "svg".to_owned(),
            ImageSaveFormat::Png => "png".to_owned(),
            ImageSaveFormat::Original => match self {
                Self::Raw { extension, .. } => {
                    normalize_image_ext(extension).unwrap_or("png").to_owned()
                }
                Self::FilePath(path) => path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .and_then(normalize_image_ext)
                    .unwrap_or("png")
                    .to_owned(),
                Self::Mermaid { .. } | Self::Render(_) => "png".to_owned(),
            },
        }
    }

    pub(in crate::ui) fn encode_for_path(
        &self,
        target_path: &Path,
        preferred: ImageSaveFormat,
    ) -> Result<Vec<u8>> {
        let target_ext = target_path
            .extension()
            .and_then(|ext| ext.to_str())
            .and_then(normalize_image_ext)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.default_extension(preferred));

        if target_ext == "svg" {
            return match self {
                Self::Mermaid {
                    source,
                    dark,
                    fallback_svg,
                } => Ok(crate::ui::diagram::export_mermaid_svg(source, *dark)
                    .unwrap_or_else(|| fallback_svg.to_string())
                    .into_bytes()),
                Self::Raw { bytes, extension } if extension.eq_ignore_ascii_case("svg") => {
                    Ok(bytes.to_vec())
                }
                Self::FilePath(path)
                    if path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) =>
                {
                    std::fs::read(path)
                        .with_context(|| tf!("Unable to read {}", "无法读取 {}", path.display()))
                }
                _ => Err(anyhow!(
                    "{}",
                    t(
                        "Cannot convert raster image to SVG",
                        "无法将位图直接保存为 SVG"
                    )
                )),
            };
        }

        // Fast lossless path when the source already matches the target format.
        match self {
            Self::Raw { bytes, extension }
                if normalize_image_ext(extension) == Some(target_ext.as_str()) =>
            {
                return Ok(bytes.to_vec());
            }
            Self::FilePath(path)
                if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .and_then(normalize_image_ext)
                    == Some(target_ext.as_str()) =>
            {
                return std::fs::read(path)
                    .with_context(|| tf!("Unable to read {}", "无法读取 {}", path.display()));
            }
            _ => {}
        }

        let (dynamic, opaque_bg) = match self {
            Self::Mermaid {
                source,
                dark,
                fallback_svg,
            } => {
                let svg = crate::ui::diagram::export_mermaid_svg(source, *dark)
                    .unwrap_or_else(|| fallback_svg.to_string());
                let (rgba, _, _) = crate::file_preview::render_svg_rgba_sized(svg.as_bytes(), 3.0)?;
                let bg = if *dark { [15, 23, 42] } else { [255, 255, 255] };
                (DynamicImage::ImageRgba8(rgba), bg)
            }
            Self::Raw { bytes, extension } => {
                if extension.eq_ignore_ascii_case("svg") {
                    let (rgba, _, _) = crate::file_preview::render_svg_rgba_sized(bytes, 3.0)?;
                    (DynamicImage::ImageRgba8(rgba), [255, 255, 255])
                } else {
                    let img = image::load_from_memory(bytes)
                        .context(t("Failed to decode image", "图片解码失败"))?;
                    (img, [255, 255, 255])
                }
            }
            Self::FilePath(path) => {
                let bytes = std::fs::read(path)
                    .with_context(|| tf!("Unable to read {}", "无法读取 {}", path.display()))?;
                if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
                {
                    let (rgba, _, _) = crate::file_preview::render_svg_rgba_sized(&bytes, 3.0)?;
                    (DynamicImage::ImageRgba8(rgba), [255, 255, 255])
                } else {
                    let img = image::load_from_memory(&bytes)
                        .context(t("Failed to decode image", "图片解码失败"))?;
                    (img, [255, 255, 255])
                }
            }
            Self::Render(render) => (render_image_to_dynamic(render)?, [255, 255, 255]),
        };

        encode_dynamic_image(&dynamic, &target_ext, opaque_bg)
    }
}

fn normalize_image_ext(raw: &str) -> Option<&'static str> {
    match raw
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpg"),
        "webp" => Some("webp"),
        "gif" => Some("gif"),
        "bmp" => Some("bmp"),
        "tif" | "tiff" => Some("tiff"),
        "ico" => Some("ico"),
        "svg" => Some("svg"),
        _ => None,
    }
}

pub(in crate::ui) fn extension_from_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/svg+xml" => "svg",
        _ => "png",
    }
}

fn render_image_to_dynamic(render: &RenderImage) -> Result<DynamicImage> {
    ensure!(
        render.frame_count() > 0,
        "{}",
        t("Image has no frames", "图片没有可用帧")
    );
    let size = render.size(0);
    let width = u32::try_from(size.width.0).unwrap_or(0);
    let height = u32::try_from(size.height.0).unwrap_or(0);
    ensure!(
        width > 0 && height > 0,
        "{}",
        t("Invalid image dimensions", "图片尺寸无效")
    );
    let mut rgba = render
        .as_bytes(0)
        .context(t("Image pixel data unavailable", "图片像素数据不可用"))?
        .to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, rgba)
        .context(t("Invalid image pixel buffer", "图片像素缓冲无效"))?;
    Ok(DynamicImage::ImageRgba8(buffer))
}

fn encode_dynamic_image(
    image: &DynamicImage,
    target_ext: &str,
    opaque_bg: [u8; 3],
) -> Result<Vec<u8>> {
    let format = match target_ext {
        "jpg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::WebP,
        "gif" => ImageFormat::Gif,
        "bmp" => ImageFormat::Bmp,
        "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => ImageFormat::Png,
    };
    let mut out = Cursor::new(Vec::new());
    if format == ImageFormat::Jpeg {
        let rgba = image.to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut rgb = image::RgbImage::new(w, h);
        for (x, y, px) in rgba.enumerate_pixels() {
            let a = u16::from(px[3]);
            let inv = 255 - a;
            let r = ((u16::from(px[0]) * a + u16::from(opaque_bg[0]) * inv + 127) / 255) as u8;
            let g = ((u16::from(px[1]) * a + u16::from(opaque_bg[1]) * inv + 127) / 255) as u8;
            let b = ((u16::from(px[2]) * a + u16::from(opaque_bg[2]) * inv + 127) / 255) as u8;
            rgb.put_pixel(x, y, image::Rgb([r, g, b]));
        }
        DynamicImage::ImageRgb8(rgb)
            .write_to(&mut out, ImageFormat::Jpeg)
            .context(t("Failed to encode JPEG", "JPEG 编码失败"))?;
    } else {
        image
            .write_to(&mut out, format)
            .context(t("Failed to encode image", "图片编码失败"))?;
    }
    Ok(out.into_inner())
}

pub(in crate::ui) fn suggested_save_filename(
    title: &str,
    source: &ImageSaveSource,
    format: ImageSaveFormat,
) -> String {
    let ext = source.default_extension(format);
    let raw_name = if !title.trim().is_empty() {
        title.trim().to_owned()
    } else if let ImageSaveSource::FilePath(path) = source {
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_owned()
    } else {
        String::new()
    };

    // Strip a known image extension so changing formats (e.g. diagram.svg -> diagram.png)
    // does not produce double extensions like `diagram.svg.png`.
    let without_ext = match raw_name.rsplit_once('.') {
        Some((stem, suffix)) if !stem.is_empty() && normalize_image_ext(suffix).is_some() => stem,
        _ => raw_name.as_str(),
    };

    let mut clean = String::with_capacity(without_ext.len());
    let mut prev_sep = false;
    for ch in without_ext.chars() {
        if ch.is_control() || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            if !prev_sep && !clean.is_empty() {
                clean.push('-');
                prev_sep = true;
            }
        } else if ch.is_whitespace() {
            if !prev_sep && !clean.is_empty() {
                clean.push(' ');
                prev_sep = true;
            }
        } else {
            clean.push(ch);
            prev_sep = false;
        }
    }
    let stem = clean.trim_matches(|ch: char| ch == '.' || ch == '-' || ch.is_whitespace());
    let fallback = match source {
        ImageSaveSource::Mermaid { .. } => "mermaid-diagram",
        _ => "image",
    };
    let stem = if stem.is_empty() { fallback } else { stem };
    format!("{stem}.{ext}")
}

fn default_save_directory(preferred: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = preferred.filter(|p| p.is_dir()) {
        return dir;
    }
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
    {
        let home_path = PathBuf::from(home);
        let downloads = home_path.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        if home_path.is_dir() {
            return home_path;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub(in crate::ui) fn prompt_save_image(
    source: ImageSaveSource,
    title: impl Into<String>,
    format: ImageSaveFormat,
    default_dir: Option<PathBuf>,
    cx: &mut App,
) {
    let title = title.into();
    let dir = default_save_directory(default_dir);
    let suggested = suggested_save_filename(&title, &source, format);
    let fallback_ext = source.default_extension(format);
    let receive_path = cx.prompt_for_new_path(&dir, Some(&suggested));
    cx.spawn(async move |cx| {
        let result: Result<Option<PathBuf>, String> = match receive_path.await {
            Ok(Ok(Some(mut path))) => {
                if path.extension().is_none() {
                    path.set_extension(&fallback_ext);
                }
                let save_path = path.clone();
                cx.background_executor()
                    .spawn(async move {
                        let bytes = source.encode_for_path(&save_path, format)?;
                        let directory = save_path.parent().unwrap_or_else(|| Path::new("."));
                        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
                        temporary.write_all(&bytes)?;
                        temporary.persist(&save_path).map_err(|error| error.error)?;
                        Ok::<PathBuf, anyhow::Error>(save_path)
                    })
                    .await
                    .map(Some)
                    .map_err(|error| error.to_string())
            }
            Ok(Ok(None)) => Ok(None),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err(t("Save dialog returned no result", "保存对话框未返回结果").to_owned()),
        };

        cx.update(|cx| match result {
            Ok(Some(path)) => {
                notices::push_global_notice(
                    notices::NoticeLevel::Success,
                    tf!("Saved to {}", "已保存到 {}", path.display()),
                    cx,
                );
            }
            Ok(None) => {}
            Err(error) => {
                notices::push_global_notice(
                    notices::NoticeLevel::Error,
                    tf!("Save failed ({error})", "保存失败（{error}）"),
                    cx,
                );
            }
        });
    })
    .detach();
}

pub(in crate::ui) fn append_save_menu_items(
    menu: gpui::component::menu::PopupMenu,
    source: ImageSaveSource,
    title: String,
    default_dir: Option<PathBuf>,
) -> gpui::component::menu::PopupMenu {
    if source.supports_svg_export() {
        let png_source = source.clone();
        let png_title = title.clone();
        let png_dir = default_dir.clone();
        menu.item(
            PopupMenuItem::new(t("Save as PNG…", "另存为 PNG…"))
                .icon(gpui::assets::IconName::Download)
                .on_click(move |_, _, cx| {
                    prompt_save_image(
                        png_source.clone(),
                        png_title.clone(),
                        ImageSaveFormat::Png,
                        png_dir.clone(),
                        cx,
                    );
                }),
        )
        .item(
            PopupMenuItem::new(t("Save as SVG…", "另存为 SVG…"))
                .icon(gpui::assets::IconName::Download)
                .on_click(move |_, _, cx| {
                    prompt_save_image(
                        source.clone(),
                        title.clone(),
                        ImageSaveFormat::Svg,
                        default_dir.clone(),
                        cx,
                    );
                }),
        )
    } else {
        let format = source.default_format();
        menu.item(
            PopupMenuItem::new(t("Save As…", "另存为…"))
                .icon(gpui::assets::IconName::Download)
                .on_click(move |_, _, cx| {
                    prompt_save_image(
                        source.clone(),
                        title.clone(),
                        format,
                        default_dir.clone(),
                        cx,
                    );
                }),
        )
    }
}

#[derive(Clone)]
pub(in crate::ui) struct ImagePreviewItem {
    pub(in crate::ui) image: Arc<RenderImage>,
    pub(in crate::ui) title: String,
    pub(in crate::ui) dimensions: Option<(u32, u32)>,
    /// Vector/diagram items fit directly into the preview stage using logical
    /// dimensions instead of shrinking by DPI or clamping at 1:1 bitmap pixels.
    pub(in crate::ui) fit_stage: bool,
    /// Ephemeral high-res renders (e.g. diagram preview SVGs) should release
    /// their GPU atlas tile when the modal closes.
    pub(in crate::ui) drop_on_close: bool,
    /// Optional lossless/vector source used by "Save As". Falls back to encoding `image`.
    pub(in crate::ui) save_source: Option<ImageSaveSource>,
}

impl ImagePreviewItem {
    pub(in crate::ui) fn new(
        image: Arc<RenderImage>,
        title: impl Into<String>,
        dimensions: Option<(u32, u32)>,
    ) -> Self {
        Self {
            image,
            title: title.into(),
            dimensions,
            fit_stage: false,
            drop_on_close: false,
            save_source: None,
        }
    }

    pub(in crate::ui) fn with_fit_stage(mut self, fit_stage: bool) -> Self {
        self.fit_stage = fit_stage;
        self
    }

    pub(in crate::ui) fn with_drop_on_close(mut self, drop_on_close: bool) -> Self {
        self.drop_on_close = drop_on_close;
        self
    }

    pub(in crate::ui) fn with_save_source(mut self, save_source: ImageSaveSource) -> Self {
        self.save_source = Some(save_source);
        self
    }

    pub(in crate::ui) fn resolved_save_source(&self) -> ImageSaveSource {
        self.save_source
            .clone()
            .unwrap_or_else(|| ImageSaveSource::Render(self.image.clone()))
    }
}

/// Computes symmetric pan limits for the lightbox stage:
/// - When scaled larger than the stage, allows panning to both edges (with a small margin).
/// - When smaller than the stage, allows dragging freely inside the stage bounds.
pub(super) fn preview_pan_limits(
    stage_w: f32,
    stage_h: f32,
    base_w: f32,
    base_h: f32,
    scale: f32,
) -> (f32, f32) {
    let w = base_w * scale;
    let h = base_h * scale;
    let max_x = if w > stage_w {
        (w - stage_w) * 0.5 + 32.0
    } else {
        ((stage_w - w) * 0.5).max(0.0)
    };
    let max_y = if h > stage_h {
        (h - stage_h) * 0.5 + 32.0
    } else {
        ((stage_h - h) * 0.5).max(0.0)
    };
    (max_x, max_y)
}

pub(super) fn clamp_preview_pan(
    pan: (f32, f32),
    stage_w: f32,
    stage_h: f32,
    base_w: f32,
    base_h: f32,
    scale: f32,
) -> (f32, f32) {
    let (max_x, max_y) = preview_pan_limits(stage_w, stage_h, base_w, base_h, scale);
    (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
}

#[derive(Clone)]
pub(in crate::ui) struct ImagePreview {
    pub(in crate::ui) items: Vec<ImagePreviewItem>,
    pub(in crate::ui) index: usize,
    pub(in crate::ui) zoom: file_preview::ZoomPan,
    pub(in crate::ui) wheel: file_preview::WheelPager,
    pub(in crate::ui) pan_drag: Option<(Point<Pixels>, (f32, f32))>,
    pub(in crate::ui) stage_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    pub(in crate::ui) base_size: std::rc::Rc<std::cell::Cell<(f32, f32)>>,
    pub(in crate::ui) focus: Option<FocusHandle>,
}

impl ImagePreview {
    pub(in crate::ui) fn new(items: Vec<ImagePreviewItem>, index: usize) -> Self {
        Self {
            items,
            index,
            zoom: file_preview::ZoomPan::default(),
            wheel: file_preview::WheelPager::default(),
            pan_drag: None,
            stage_bounds: std::rc::Rc::new(std::cell::Cell::new(Bounds::default())),
            base_size: std::rc::Rc::new(std::cell::Cell::new((0.0, 0.0))),
            focus: None,
        }
    }

    pub(in crate::ui) fn reset_view(&mut self) {
        self.zoom.reset();
        self.pan_drag = None;
    }

    pub(super) fn set_pan_clamped(
        &mut self,
        pan: (f32, f32),
        bounds: Bounds<Pixels>,
        base_w: f32,
        base_h: f32,
    ) -> bool {
        let cw = f32::from(bounds.size.width);
        let ch = f32::from(bounds.size.height);
        if cw <= 0.0 || ch <= 0.0 || base_w <= 0.0 || base_h <= 0.0 {
            return false;
        }
        let clamped = clamp_preview_pan(pan, cw, ch, base_w, base_h, self.zoom.scale);
        if (clamped.0 - self.zoom.pan.0).abs() > 0.25 || (clamped.1 - self.zoom.pan.1).abs() > 0.25
        {
            self.zoom.pan = clamped;
            true
        } else {
            false
        }
    }

    pub(super) fn zoom_at(
        &mut self,
        factor: f32,
        cursor: Option<Point<Pixels>>,
        bounds: Bounds<Pixels>,
        base_w: f32,
        base_h: f32,
    ) -> bool {
        let old_scale = self.zoom.scale;
        let mut new_scale =
            (old_scale * factor).clamp(file_preview::MIN_ZOOM, file_preview::MAX_ZOOM);
        if (new_scale - 1.0).abs() < 0.03 {
            new_scale = 1.0;
        }
        if !factor.is_finite() || factor <= 0.0 || (new_scale - old_scale).abs() < 1e-4 {
            return false;
        }
        let ratio = new_scale / old_scale;
        let cw = f32::from(bounds.size.width);
        let ch = f32::from(bounds.size.height);
        let next_pan = if let Some(pos) = cursor
            && cw > 0.0
            && ch > 0.0
        {
            let cx = f32::from(bounds.origin.x) + cw * 0.5;
            let cy = f32::from(bounds.origin.y) + ch * 0.5;
            let dx = f32::from(pos.x) - cx;
            let dy = f32::from(pos.y) - cy;
            (
                dx - (dx - self.zoom.pan.0) * ratio,
                dy - (dy - self.zoom.pan.1) * ratio,
            )
        } else {
            (self.zoom.pan.0 * ratio, self.zoom.pan.1 * ratio)
        };
        self.zoom.scale = new_scale;
        self.zoom.pan = if cw > 0.0 && ch > 0.0 && base_w > 0.0 && base_h > 0.0 {
            if new_scale <= 1.0 && old_scale > 1.0 {
                (0.0, 0.0)
            } else {
                clamp_preview_pan(next_pan, cw, ch, base_w, base_h, new_scale)
            }
        } else {
            (0.0, 0.0)
        };
        true
    }

    pub(super) fn rect_for_base(
        &self,
        container: Bounds<Pixels>,
        base_w: f32,
        base_h: f32,
    ) -> Option<Bounds<Pixels>> {
        let cw = f32::from(container.size.width);
        let ch = f32::from(container.size.height);
        if cw <= 0.0 || ch <= 0.0 || base_w <= 0.0 || base_h <= 0.0 {
            return None;
        }
        let w = base_w * self.zoom.scale;
        let h = base_h * self.zoom.scale;
        let (px_x, px_y) =
            clamp_preview_pan(self.zoom.pan, cw, ch, base_w, base_h, self.zoom.scale);
        let x = container.origin.x + px((cw - w) * 0.5 + px_x);
        let y = container.origin.y + px((ch - h) * 0.5 + px_y);
        Some(Bounds::new(point(x, y), size(px(w), px(h))))
    }

    pub(in crate::ui) fn drop_ephemeral_images(&mut self, window: &mut Window) {
        for item in &self.items {
            if item.drop_on_close {
                let _ = window.drop_image(item.image.clone());
            }
        }
    }
}

pub(super) enum DraftKind {
    Image(ImageAttachment, Arc<RenderImage>),
    File(FileAttachment, Option<TempDir>),
    Context(ContextAttachment),
}

pub(super) enum AttachmentSource {
    File(PathBuf),
    EncodedImage(Vec<u8>, ImageFormat),
    Bitmap(Vec<u8>),
    Context(ContextAttachment),
}

impl DraftAttachment {
    fn new(kind: DraftKind) -> Self {
        Self {
            id: Uuid::new_v4(),
            kind,
        }
    }

    pub(super) fn restored(attachments: Attachments) -> Vec<Self> {
        attachments
            .images
            .into_iter()
            .filter_map(|image| {
                render_image(&image).map(|preview| Self::new(DraftKind::Image(image, preview)))
            })
            .chain(
                attachments
                    .files
                    .into_iter()
                    .map(|file| Self::new(DraftKind::File(file, None))),
            )
            .chain(
                attachments
                    .contexts
                    .into_iter()
                    .map(|ctx| Self::new(DraftKind::Context(ctx))),
            )
            .collect()
    }
}

pub(super) fn payload(drafts: &[DraftAttachment]) -> (Attachments, Vec<Arc<RenderImage>>) {
    let mut attachments = Attachments::default();
    let mut previews = Vec::new();
    for draft in drafts {
        match &draft.kind {
            DraftKind::Image(image, preview) => {
                attachments.images.push(image.clone());
                previews.push(preview.clone());
            }
            DraftKind::File(file, _) => attachments.files.push(file.clone()),
            DraftKind::Context(ctx) => attachments.contexts.push(ctx.clone()),
        }
    }
    (attachments, previews)
}

pub(super) fn keep(drafts: Vec<DraftAttachment>) {
    for draft in drafts {
        if let DraftKind::File(_, Some(dir)) = draft.kind {
            let _ = dir.keep();
        }
    }
}

pub(super) fn clipboard_sources(item: Option<&ClipboardItem>) -> Result<Vec<AttachmentSource>> {
    let entries = item.map_or(&[][..], ClipboardItem::entries);
    let files = entries
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
            _ => None,
        })
        .flatten()
        .cloned()
        .map(AttachmentSource::File)
        .collect::<Vec<_>>();
    if !files.is_empty() {
        return Ok(files);
    }
    let image = entries.iter().find_map(|entry| match entry {
        ClipboardEntry::Image(image) => Some(image),
        _ => None,
    });
    if image.is_none()
        && entries
            .iter()
            .any(|entry| matches!(entry, ClipboardEntry::String(_)))
    {
        return Ok(Vec::new());
    }
    // GPUI's Windows backend recognizes CF_DIB, but may miss a CF_DIBV5-only
    // clipboard or prepend the wrong BMP offset for extended bitmap headers.
    #[cfg(windows)]
    if image.is_none_or(|image| image.format == GpuiImageFormat::Bmp)
        && let Some(bytes) = clipboard_bitmap()?
    {
        return Ok(vec![AttachmentSource::Bitmap(bytes)]);
    }
    let Some(image) = image else {
        return Ok(Vec::new());
    };
    let format = match image.format {
        GpuiImageFormat::Png => ImageFormat::Png,
        GpuiImageFormat::Jpeg => ImageFormat::Jpeg,
        GpuiImageFormat::Webp => ImageFormat::WebP,
        GpuiImageFormat::Gif => ImageFormat::Gif,
        GpuiImageFormat::Bmp => ImageFormat::Bmp,
        GpuiImageFormat::Tiff => ImageFormat::Tiff,
        GpuiImageFormat::Ico => ImageFormat::Ico,
        _ => {
            return Err(anyhow!(
                "{}",
                t(
                    "Unsupported clipboard image format; save it as a file and attach it instead",
                    "剪贴板里的图片格式无法读取，请保存成文件后添加",
                )
            ));
        }
    };
    ensure!(
        image.bytes().len() as u64 <= MAX_FILE_BYTES,
        "{}",
        t("Clipboard image exceeds 20 MiB", "剪贴板图片超过 20 MiB")
    );
    Ok(vec![AttachmentSource::EncodedImage(
        image.bytes().to_vec(),
        format,
    )])
}

#[cfg(windows)]
fn clipboard_bitmap() -> Result<Option<Vec<u8>>> {
    use windows_sys::Win32::System::{
        DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_DIB, CF_DIBV5},
    };
    let formats = [u32::from(CF_DIBV5), u32::from(CF_DIB)];
    // The clipboard owns its handles. Copy while locked and release before decoding.
    unsafe {
        if !formats
            .iter()
            .any(|&format| IsClipboardFormatAvailable(format) != 0)
        {
            return Ok(None);
        }
        ensure!(
            OpenClipboard(std::ptr::null_mut()) != 0,
            "{}",
            t(
                "Failed to read clipboard; please try again",
                "无法读取剪贴板，请重试"
            )
        );
    }
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }
    let _close = Close;
    for format in formats {
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                continue;
            }
            let size = GlobalSize(handle);
            ensure!(
                size <= MAX_BITMAP_BYTES,
                "{}",
                t("Clipboard bitmap exceeds 128 MiB", "剪贴板位图超过 128 MiB")
            );
            let ptr = GlobalLock(handle).cast::<u8>();
            if ptr.is_null() {
                continue;
            }
            let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
            GlobalUnlock(handle);
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

pub(super) fn prepare(
    sources: Vec<AttachmentSource>,
    directory: &Path,
    existing: usize,
) -> (Vec<DraftAttachment>, Option<String>) {
    let mut drafts = Vec::new();
    let mut errors = Vec::new();
    for source in sources {
        let number = existing + drafts.len() + 1;
        if let Err(error) = check_count(number) {
            errors.push(error.to_string());
            break;
        }
        let paste_name = || tf!("pasted-image-{number}.png", "粘贴图片-{number}.png");
        let result = match source {
            AttachmentSource::File(path) => prepare_path(&path, directory).map(DraftKind::from),
            AttachmentSource::EncodedImage(bytes, format) => decode(Cursor::new(bytes), format)
                .and_then(|image| prepare_image(paste_name(), image))
                .map(DraftKind::from)
                .with_context(|| t("Failed to decode clipboard image", "无法解码剪贴板图片")),
            AttachmentSource::Bitmap(bytes) => decode_bitmap(&bytes)
                .and_then(|image| prepare_image(paste_name(), image))
                .map(DraftKind::from)
                .with_context(|| t("Failed to decode clipboard bitmap", "无法解码剪贴板位图")),
            AttachmentSource::Context(ctx) => Ok(DraftKind::Context(ctx)),
        };
        match result {
            Ok(draft) => drafts.push(DraftAttachment::new(draft)),
            Err(error) => errors.push(format!("{error:#}")),
        }
    }
    (drafts, (!errors.is_empty()).then(|| errors.join("\n")))
}

impl From<PreparedAttachment> for DraftKind {
    fn from(attachment: PreparedAttachment) -> Self {
        match attachment {
            PreparedAttachment::Image(image, pixels) => Self::Image(image, preview(pixels)),
            PreparedAttachment::File(file, dir) => Self::File(file, Some(dir)),
        }
    }
}

pub(super) fn render_image(attachment: &ImageAttachment) -> Option<Arc<RenderImage>> {
    let bytes = decode_base64(&attachment.data)?;
    let image = decode_message_image(&bytes, &attachment.mime_type)?;
    Some(preview(image))
}

pub(super) fn read_message_image(
    mime_type: String,
    data: String,
) -> Option<(ImageAttachment, Arc<RenderImage>)> {
    let bytes = decode_base64(&data)?;
    let image = decode_message_image(&bytes, &mime_type)?;
    Some((
        ImageAttachment {
            name: t("History image", "历史图片").into(),
            mime_type,
            data,
            width: image.width(),
            height: image.height(),
        },
        preview(image),
    ))
}

pub(super) fn load_message_image(path: &Path) -> Option<(ImageAttachment, Arc<RenderImage>)> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    let format = image::guess_format(&bytes)
        .ok()
        .or_else(|| ImageFormat::from_path(path).ok())?;
    let image = decode(Cursor::new(&bytes), format).ok()?;
    Some((
        ImageAttachment {
            name: path.file_name()?.to_string_lossy().into_owned(),
            mime_type: format.to_mime_type().into(),
            data: encode_base64(&bytes),
            width: image.width(),
            height: image.height(),
        },
        preview(image),
    ))
}

fn decode_message_image(bytes: &[u8], mime_type: &str) -> Option<DynamicImage> {
    let format =
        ImageFormat::from_mime_type(mime_type).or_else(|| image::guess_format(bytes).ok())?;
    decode(Cursor::new(bytes), format).ok()
}

pub(super) fn decode_attachment_image_bytes(
    attachment: &ImageAttachment,
) -> Option<(&'static str, Vec<u8>)> {
    let bytes = decode_base64(&attachment.data)?;
    let ext = match ImageFormat::from_mime_type(&attachment.mime_type) {
        Some(ImageFormat::Jpeg) => "jpg",
        Some(ImageFormat::WebP) => "webp",
        Some(ImageFormat::Gif) => "gif",
        Some(ImageFormat::Bmp) => "bmp",
        _ => "png",
    };
    Some((ext, bytes))
}

fn preview(image: DynamicImage) -> Arc<RenderImage> {
    let mut bgra = resize_image(image).into_rgba8();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(bgra)]))
}

fn decode_bitmap(bytes: &[u8]) -> Result<DynamicImage> {
    let header = bytes.get(..4).with_context(|| {
        t(
            "Clipboard bitmap is missing a file header",
            "剪贴板位图缺少文件头",
        )
    })?;
    let header_size = u32::from_le_bytes(header.try_into().unwrap());
    if matches!(header_size, 108 | 124) {
        let header = bytes.get(..header_size as usize).with_context(|| {
            t(
                "Clipboard bitmap header is incomplete",
                "剪贴板位图的文件头不完整",
            )
        })?;
        let depth = u16::from_le_bytes(header[14..16].try_into().unwrap());
        let colors = match u32::from_le_bytes(header[32..36].try_into().unwrap()) {
            0 if depth <= 8 => 1 << depth,
            count => count,
        };
        // The RGB masks of a packed V4/V5 bitmap are inside its header.
        // Supplying the pixel offset avoids the decoder assuming extra masks.
        let offset = 14 + u64::from(header_size) + u64::from(colors) * 4;
        let size = 14 + bytes.len() as u64;
        ensure!(
            offset < size,
            "{}",
            t(
                "Clipboard bitmap is missing pixel data",
                "剪贴板位图缺少像素数据"
            )
        );
        let mut bmp = Vec::with_capacity(size as usize);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&(size as u32).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&(offset as u32).to_le_bytes());
        bmp.extend_from_slice(bytes);
        return decode(Cursor::new(bmp), ImageFormat::Bmp);
    }
    let mut decoder = BmpDecoder::new_without_file_header(Cursor::new(bytes))?;
    decoder.set_limits(image_limits())?;
    Ok(DynamicImage::from_decoder(decoder)?)
}

impl Workspace {
    pub(super) fn attachment_target(&self) -> Option<(String, Uuid)> {
        self.attachment_target_for(ChatSurface::Main)
    }

    pub(super) fn attachment_target_for(&self, surface: ChatSurface) -> Option<(String, Uuid)> {
        let task = self.chat_surface_task(surface)?;
        let chat = self.chats.tasks.get(&task.slug)?;
        (self.form.is_none()
            && !self.is_processing()
            && (self.connection.is_some() || self.settings.can_use_provider(task.agent))
            && chat.core.phase.accepts_draft())
        .then(|| (task.slug.clone(), chat.generation))
    }

    pub(in crate::ui) fn insert_browser_selection_into_composer(
        &mut self,
        context: ContextAttachment,
        comment: String,
        screenshot_png: Option<Vec<u8>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> std::result::Result<String, &'static str> {
        self.insert_context_annotation_into_composer(context, comment, screenshot_png, window, cx)
    }

    pub(in crate::ui) fn insert_flow_into_composer(
        &mut self,
        context: &ContextAttachment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String, &'static str> {
        let (slug, _) = self
            .attachment_target()
            .ok_or(t("Open an available chat first", "请先打开可用的会话"))?;
        let chat = self
            .chats
            .tasks
            .get_mut(&slug)
            .ok_or(t("Connect to a chat first", "请先连接会话"))?;
        if chat.attachment_import.is_some() {
            return Err(t(
                "Attachments are being added. Try again shortly.",
                "正在添加其他附件，请稍后重试",
            ));
        }
        let drafts = &mut chat.draft_attachments;
        let previous = drafts
            .iter_mut()
            .find(|item| matches!(&item.kind, DraftKind::Context(c) if system_flow::is_flow(c)));
        if let Some(draft) = previous {
            draft.kind = DraftKind::Context(context.clone());
        } else {
            if check_count(drafts.len() + 1).is_err() {
                return Err(t(
                    "Remove an attachment before adding the flow",
                    "附件已满，请移除一个附件后再带入流程",
                ));
            }
            drafts.push(DraftAttachment::new(DraftKind::Context(context.clone())));
        }
        chat.attachment_error = None;
        self.chats.input.update(cx, |input, cx| {
            let existing = input.value();
            let instruction = system_flow::instruction();
            if !existing.contains(instruction) {
                let merged = browser_pane::merge_composer_text(&existing, instruction);
                input.set_value(merged, window, cx);
            }
            input.focus(window, cx);
        });
        self.persist_active_draft(cx);
        Ok(tf!(
            "Added {} to the chat draft",
            "已将{}带入会话框",
            context.label
        ))
    }

    pub(in crate::ui) fn insert_context_annotation_into_composer(
        &mut self,
        context: ContextAttachment,
        comment: String,
        screenshot_png: Option<Vec<u8>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> std::result::Result<String, &'static str> {
        let label = if context.label.trim().is_empty() {
            t("Annotation", "标注").to_owned()
        } else {
            context.label.trim().to_owned()
        };
        let full_text = browser_pane::merge_composer_text(&context.content, &comment);
        if let Some(group_id) = self.view.library.active_group() {
            if !comment.trim().is_empty() {
                let existing = self.groups.input.read(cx).value().to_string();
                let merged = browser_pane::merge_composer_text(&existing, &comment);
                self.groups.input.update(cx, |input, cx| {
                    input.set_value(merged.clone(), window, cx);
                    input.focus(window, cx);
                });
                if merged.trim().is_empty() {
                    self.ui_state.group_drafts.remove(&group_id);
                } else {
                    self.ui_state.group_drafts.insert(group_id, merged);
                }
                self.schedule_ui_state_save(cx);
            } else {
                self.groups.input.update(cx, |input, cx| {
                    input.focus(window, cx);
                });
            }
            let has_image = screenshot_png.is_some();
            let mut sources = Vec::with_capacity(2);
            if let Some(bytes) = screenshot_png {
                sources.push(AttachmentSource::EncodedImage(bytes, ImageFormat::Png));
            }
            sources.push(AttachmentSource::Context(context));
            self.import_group_attachments(group_id, std::future::ready(Ok(sources)), cx);
            return Ok(if has_image {
                tf!(
                    "Added {label} and screenshot to group input",
                    "已将{label}与截图带入群聊输入框"
                )
            } else {
                tf!("Added {label} to group input", "已将{label}带入群聊输入框")
            });
        }

        if task(&self.view).is_some() {
            if let Some((slug, generation)) = self.attachment_target() {
                if !comment.trim().is_empty() {
                    let existing = self.chats.input.read(cx).value().to_string();
                    let merged = browser_pane::merge_composer_text(&existing, &comment);
                    self.chats.input.update(cx, |input, cx| {
                        input.set_value(merged, window, cx);
                        input.focus(window, cx);
                    });
                    self.persist_active_draft(cx);
                } else {
                    self.chats.input.update(cx, |input, cx| {
                        input.focus(window, cx);
                    });
                }
                let has_image = screenshot_png.is_some();
                let mut sources = Vec::with_capacity(2);
                if let Some(bytes) = screenshot_png {
                    sources.push(AttachmentSource::EncodedImage(bytes, ImageFormat::Png));
                }
                sources.push(AttachmentSource::Context(context));
                self.import_chat_attachments(slug, generation, std::future::ready(Ok(sources)), cx);
                return Ok(if has_image {
                    tf!(
                        "Added {label} and screenshot to chat input",
                        "已将{label}与截图带入会话框"
                    )
                } else {
                    tf!("Added {label} to chat input", "已将{label}带入会话框")
                });
            }

            let existing = self.chats.input.read(cx).value().to_string();
            let merged = browser_pane::merge_composer_text(&existing, &full_text);
            self.chats.input.update(cx, |input, cx| {
                input.set_value(merged, window, cx);
                input.focus(window, cx);
            });
            self.persist_active_draft(cx);
            if let Some(bytes) = screenshot_png {
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(
                    GpuiImageFormat::Png,
                    bytes,
                )));
                return Ok(tf!(
                    "Added {label} to chat input (selection screenshot copied to clipboard)",
                    "已将{label}带入会话框（选区截图已复制到剪贴板）"
                ));
            }
            return Ok(tf!("Added {label} to chat input", "已将{label}带入会话框"));
        }

        Err(t(
            "Open or create a session before inserting",
            "请先打开或新建一个会话后再带入",
        ))
    }

    pub(super) fn choose_chat_attachments(
        &mut self,
        slug: String,
        generation: Uuid,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("Attach files", "添加附件").into()),
        });
        self.import_chat_attachments(
            slug,
            generation,
            async move {
                let paths = paths
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())?
                    .unwrap_or_default();
                Ok(paths.into_iter().map(AttachmentSource::File).collect())
            },
            cx,
        );
    }

    pub(super) fn paste_chat_attachments_for(
        &mut self,
        surface: ChatSurface,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((slug, generation)) = self.attachment_target_for(surface) else {
            return false;
        };
        let clipboard = cx.read_from_clipboard();
        let sources = clipboard_sources(clipboard.as_ref()).map_err(|error| error.to_string());
        if sources.as_ref().is_ok_and(Vec::is_empty) {
            return false;
        }
        self.import_chat_attachments(slug, generation, std::future::ready(sources), cx);
        true
    }

    pub(super) fn import_chat_attachments(
        &mut self,
        slug: String,
        generation: Uuid,
        sources: impl Future<Output = std::result::Result<Vec<AttachmentSource>, String>> + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self
            .chats
            .tasks
            .get_mut(&slug)
            .filter(|chat| chat.generation == generation)
        else {
            return;
        };
        if chat.attachment_import.is_some() {
            chat.attachment_error =
                Some(t("Attaching files, please wait", "正在添加附件，请稍候").into());
            cx.notify();
            return;
        }
        let import = Uuid::new_v4();
        chat.attachment_import = Some(import);
        chat.attachment_error = None;
        let directory = self.chats.attachment_dir.clone();
        let existing = chat.draft_attachments.len();
        cx.spawn(async move |this, cx| {
            let (prepared, error) = match sources.await {
                Ok(sources) if sources.is_empty() => (Vec::new(), None),
                Ok(sources) => {
                    cx.background_executor()
                        .spawn(async move { prepare(sources, &directory, existing) })
                        .await
                }
                Err(error) => (Vec::new(), Some(error)),
            };
            let _ = this.update(cx, |s, cx| {
                if let Some(chat) = s.chats.tasks.get_mut(&slug).filter(|chat| {
                    chat.generation == generation && chat.attachment_import == Some(import)
                }) {
                    chat.attachment_import = None;
                    chat.draft_attachments.extend(prepared);
                    chat.attachment_error = error;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn choose_group_attachments(&mut self, group_id: Uuid, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("Attach files", "添加附件").into()),
        });
        self.import_group_attachments(
            group_id,
            async move {
                let paths = paths
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())?
                    .unwrap_or_default();
                Ok(paths.into_iter().map(AttachmentSource::File).collect())
            },
            cx,
        );
    }

    pub(super) fn paste_group_attachments(
        &mut self,
        group_id: Uuid,
        cx: &mut Context<Self>,
    ) -> bool {
        let clipboard = cx.read_from_clipboard();
        let sources = clipboard_sources(clipboard.as_ref()).map_err(|error| error.to_string());
        if sources.as_ref().is_ok_and(Vec::is_empty) {
            return false;
        }
        self.import_group_attachments(group_id, std::future::ready(sources), cx);
        true
    }

    pub(super) fn import_group_attachments(
        &mut self,
        group_id: Uuid,
        sources: impl Future<Output = std::result::Result<Vec<AttachmentSource>, String>> + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.view.library.group(group_id).is_none() {
            return;
        }
        let draft = self.groups.attachment_drafts.entry(group_id).or_default();
        if draft.importing.is_some() {
            draft.error = Some(t("Attaching files, please wait", "正在添加附件，请稍候").into());
            cx.notify();
            return;
        }
        let import = Uuid::new_v4();
        draft.importing = Some(import);
        draft.error = None;
        let existing = draft.items.len();
        let directory = self.chats.attachment_dir.clone();
        cx.spawn(async move |this, cx| {
            let (prepared, error) = match sources.await {
                Ok(sources) if sources.is_empty() => (Vec::new(), None),
                Ok(sources) => {
                    cx.background_executor()
                        .spawn(async move { prepare(sources, &directory, existing) })
                        .await
                }
                Err(error) => (Vec::new(), Some(error)),
            };
            let _ = this.update(cx, |s, cx| {
                if let Some(draft) = s
                    .groups
                    .attachment_drafts
                    .get_mut(&group_id)
                    .filter(|d| d.importing == Some(import))
                {
                    draft.importing = None;
                    draft.items.extend(prepared);
                    draft.error = error;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn draft_attachment(
        &self,
        draft: &DraftAttachment,
        slug: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.draft_attachment_for(draft, DraftOwner::Chat(slug.to_owned()), cx)
    }

    pub(super) fn group_draft_attachment(
        &self,
        draft: &DraftAttachment,
        group_id: Uuid,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.draft_attachment_for(draft, DraftOwner::Group(group_id), cx)
    }

    fn remove_owner_draft_attachment(
        &mut self,
        owner: &DraftOwner,
        id: Uuid,
        cx: &mut Context<Self>,
    ) {
        match owner {
            DraftOwner::Chat(slug) => {
                if let Some(chat) = self.chats.tasks.get_mut(slug) {
                    chat.draft_attachments.retain(|a| a.id != id);
                    chat.attachment_error = None;
                    cx.notify();
                }
            }
            DraftOwner::Group(group_id) => {
                if let Some(draft) = self.groups.attachment_drafts.get_mut(group_id) {
                    draft.items.retain(|a| a.id != id);
                    draft.error = None;
                    cx.notify();
                }
            }
        }
    }

    fn draft_attachment_for(
        &self,
        draft: &DraftAttachment,
        owner: DraftOwner,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = draft.id;
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let name = match &draft.kind {
            DraftKind::Image(image, _) => &image.name,
            DraftKind::File(file, _) => &file.name,
            DraftKind::Context(ctx) => &ctx.label,
        };
        let remove_label = tf!("Remove attachment · {name}", "移除附件 · {name}");
        match &draft.kind {
            DraftKind::Image(image, preview) => {
                let tip = tf!(
                    "{name} ({}×{}) · Click to view full size",
                    "{name}（{}×{}）· 点击查看大图",
                    image.width,
                    image.height
                );
                let remove_owner = owner.clone();
                let preview_owner = owner;
                let preview_id = id;
                div()
                    .id(SharedString::from(format!("draft-attachment-{id}")))
                    .role(Role::Group)
                    .aria_label(name.clone())
                    .relative()
                    .pt(px(6.))
                    .pr(px(6.))
                    .flex_shrink_0()
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(
                        div()
                            .id(SharedString::from(format!("draft-image-frame-{id}")))
                            .size(px(62.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(12.))
                            .border_1()
                            .border_color(surfaces.accent_edge)
                            .bg(surfaces.card)
                            .shadow_xs()
                            .cursor_pointer()
                            .hover(|s| s.border_color(theme.ring))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, w, cx| {
                                let drafts: &[DraftAttachment] = match &preview_owner {
                                    DraftOwner::Chat(slug) => s
                                        .chats
                                        .tasks
                                        .get(slug)
                                        .map_or(&[], |c| c.draft_attachments.as_slice()),
                                    DraftOwner::Group(group_id) => s
                                        .groups
                                        .attachment_drafts
                                        .get(group_id)
                                        .map_or(&[], |d| d.items.as_slice()),
                                };
                                let mut items = Vec::new();
                                let mut active_index = 0usize;
                                for item in drafts {
                                    if let DraftKind::Image(img_meta, render) = &item.kind {
                                        if item.id == preview_id {
                                            active_index = items.len();
                                        }
                                        let save_source = decode_base64(&img_meta.data)
                                            .map(|bytes| ImageSaveSource::Raw {
                                                bytes: Arc::from(bytes),
                                                extension: extension_from_mime(&img_meta.mime_type)
                                                    .to_owned(),
                                            })
                                            .unwrap_or_else(|| {
                                                ImageSaveSource::Render(render.clone())
                                            });
                                        items.push(
                                            ImagePreviewItem::new(
                                                render.clone(),
                                                img_meta.name.clone(),
                                                Some((img_meta.width, img_meta.height)),
                                            )
                                            .with_save_source(save_source),
                                        );
                                    }
                                }
                                if !items.is_empty() {
                                    s.click(
                                        Click::OpenImagePreview(ImagePreview::new(
                                            items,
                                            active_index,
                                        )),
                                        w,
                                        cx,
                                    );
                                }
                            }))
                            .child(
                                img(preview.clone())
                                    .w(px(56.))
                                    .h(px(56.))
                                    .rounded(px(9.))
                                    .object_fit(ObjectFit::Cover),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("remove-attachment-{id}")))
                            .role(Role::Button)
                            .aria_label(remove_label)
                            .absolute()
                            .top_0()
                            .right_0()
                            .size(px(18.))
                            .rounded_full()
                            .bg(surfaces.card)
                            .border_1()
                            .border_color(surfaces.accent_edge)
                            .shadow_xs()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(theme.muted_foreground)
                            .hover(|s| {
                                s.bg(theme.danger)
                                    .border_color(theme.danger)
                                    .text_color(theme.danger_foreground)
                            })
                            .tooltip(|w, cx| {
                                Tooltip::new(t("Remove attachment", "移除附件")).build(w, cx)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                s.remove_owner_draft_attachment(&remove_owner, id, cx);
                            }))
                            .child(Icon::new(gpui::assets::IconName::X).with_size(px(10.))),
                    )
                    .into_any_element()
            }
            DraftKind::File(..) => {
                let tip = name.clone();
                let remove_owner = owner;
                div()
                    .id(SharedString::from(format!("draft-attachment-{id}")))
                    .role(Role::Group)
                    .aria_label(name.clone())
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .h(px(36.))
                    .max_w(px(228.))
                    .pl_1p5()
                    .pr_1p5()
                    .gap_2()
                    .rounded(px(11.))
                    .border_1()
                    .border_color(surfaces.accent_edge)
                    .bg(surfaces.card)
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(
                        row()
                            .size(px(24.))
                            .rounded(px(7.))
                            .flex_shrink_0()
                            .justify_center()
                            .bg(theme.primary.opacity(0.12))
                            .child(
                                Icon::new(IconName::FileText)
                                    .with_size(px(13.))
                                    .text_color(theme.primary),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("remove-attachment-{id}")))
                            .role(Role::Button)
                            .aria_label(remove_label)
                            .size(px(20.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_color(theme.muted_foreground)
                            .hover(|s| s.bg(surfaces.over).text_color(theme.foreground))
                            .tooltip(|w, cx| {
                                Tooltip::new(t("Remove attachment", "移除附件")).build(w, cx)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                s.remove_owner_draft_attachment(&remove_owner, id, cx);
                            }))
                            .child(Icon::new(gpui::assets::IconName::X).with_size(px(11.))),
                    )
                    .into_any_element()
            }
            DraftKind::Context(ctx) => {
                let tip = ctx.content.clone();
                let label = ctx.label.clone();
                let summary = ctx.summary.trim().to_owned();
                let icon = if matches!(
                    label.as_str(),
                    "网页标注" | "Web annotation" | "Web Annotation"
                ) {
                    IconName::Globe
                } else {
                    IconName::FileText
                };
                let remove_owner = owner;
                div()
                    .id(SharedString::from(format!("draft-attachment-{id}")))
                    .role(Role::Group)
                    .aria_label(label.clone())
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .h(px(36.))
                    .max_w(px(260.))
                    .pl_1p5()
                    .pr_1p5()
                    .gap_2()
                    .rounded(px(11.))
                    .border_1()
                    .border_color(surfaces.accent_edge)
                    .bg(surfaces.card)
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(
                        row()
                            .size(px(24.))
                            .rounded(px(7.))
                            .flex_shrink_0()
                            .justify_center()
                            .bg(theme.primary.opacity(0.12))
                            .child(Icon::new(icon).with_size(px(13.)).text_color(theme.primary)),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(label),
                    )
                    .when(!summary.is_empty(), |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(summary),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("remove-attachment-{id}")))
                            .role(Role::Button)
                            .aria_label(remove_label)
                            .size(px(20.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_color(theme.muted_foreground)
                            .hover(|s| s.bg(surfaces.over).text_color(theme.foreground))
                            .tooltip(|w, cx| {
                                Tooltip::new(t("Remove annotation reference", "移除标注引用"))
                                    .build(w, cx)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                s.remove_owner_draft_attachment(&remove_owner, id, cx);
                            }))
                            .child(Icon::new(gpui::assets::IconName::X).with_size(px(11.))),
                    )
                    .into_any_element()
            }
        }
    }

    pub(in crate::ui) fn image_preview_modal(
        &self,
        surfaces: &Surfaces,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let preview = self.image_preview.as_ref()?;
        let total = preview.items.len();
        let current = preview.items.get(preview.index)?;
        let theme = cx.theme();
        let dark = theme.is_dark();
        let backdrop = Hsla::from(rgba(if dark { 0x050712c8 } else { 0x10182b72 }));
        let modal_bg = theme.popover;
        let stage_bg = Hsla::from(rgba(if dark { 0x111528ee } else { 0xeef1faee }));

        let viewport = window.viewport_size();
        let vp_w = f32::from(viewport.width);
        let vp_h = f32::from(viewport.height);
        let modal_w = (vp_w * 0.86).clamp(360.0, 1120.0);
        let modal_h = (vp_h * 0.84).clamp(300.0, 820.0);
        let header_h = 48.0_f32;
        let stage_w = (modal_w - 2.0).max(200.0);
        let stage_h = (modal_h - header_h - 2.0).max(160.0);
        let avail_w = (stage_w - 32.0).max(120.0);
        let avail_h = (stage_h - 32.0).max(120.0);

        let intrinsic = current.image.size(0);
        let (img_w, img_h) = current.dimensions.unwrap_or((
            u32::from(intrinsic.width).max(1),
            u32::from(intrinsic.height).max(1),
        ));
        let (draw_w, draw_h) = if current.fit_stage {
            let logical_w = (img_w.max(1)) as f32;
            let logical_h = (img_h.max(1)) as f32;
            let fit_scale = (avail_w / logical_w).min(avail_h / logical_h).min(2.0);
            (
                (logical_w * fit_scale).max(1.0),
                (logical_h * fit_scale).max(1.0),
            )
        } else {
            let scale_factor = window.scale_factor().max(1.0);
            let logical_w = (img_w.max(1)) as f32 / scale_factor;
            let logical_h = (img_h.max(1)) as f32 / scale_factor;
            let fit_scale = (avail_w / logical_w).min(avail_h / logical_h).min(1.0);
            (
                (logical_w * fit_scale).max(1.0),
                (logical_h * fit_scale).max(1.0),
            )
        };
        preview.base_size.set((draw_w, draw_h));
        let stage_local = Bounds::new(point(px(0.), px(0.)), size(px(stage_w), px(stage_h)));
        let img_rect = preview
            .rect_for_base(stage_local, draw_w, draw_h)
            .unwrap_or_else(|| {
                Bounds::new(
                    point(px((stage_w - draw_w) * 0.5), px((stage_h - draw_h) * 0.5)),
                    size(px(draw_w), px(draw_h)),
                )
            });
        let stage_bounds_cell = preview.stage_bounds.clone();
        let zoom_percent = preview.zoom.percent();
        let can_zoom_in = preview.zoom.can_zoom_in();
        let can_zoom_out = preview.zoom.can_zoom_out();
        let is_zoomed = preview.zoom.is_zoomed();
        let (pan_max_x, pan_max_y) =
            preview_pan_limits(stage_w, stage_h, draw_w, draw_h, preview.zoom.scale);
        let can_pan = pan_max_x > 1.0 || pan_max_y > 1.0;
        let is_grabbing = preview.pan_drag.is_some();
        let modal_focus = preview.focus.clone();
        let title_tip = current.title.clone();
        let save_source = current.resolved_save_source();
        let save_title = current.title.clone();
        let save_dir = self.view.work_dir.clone();
        let save_supports_svg = save_source.supports_svg_export();
        let save_shortcut_tip = if cfg!(target_os = "macos") {
            t("Save As (⌘S)", "另存为 (⌘S)")
        } else {
            t("Save As (Ctrl+S)", "另存为 (Ctrl+S)")
        };
        let save_button: AnyElement = if save_supports_svg {
            let menu_source = save_source.clone();
            let menu_title = save_title.clone();
            let menu_dir = save_dir.clone();
            Button::new("image-preview-save")
                .debug_selector(|| "image-preview-save".into())
                .ghost()
                .xsmall()
                .h(px(28.))
                .px_2p5()
                .rounded_full()
                .bg(surfaces.over)
                .border_1()
                .border_color(surfaces.line)
                .accessibility_label(t("Save As", "另存为"))
                .tooltip(save_shortcut_tip)
                .child(
                    row()
                        .items_center()
                        .gap_1()
                        .child(Icon::new(gpui::assets::IconName::Download).with_size(px(13.)))
                        .child(t("Save As", "另存为"))
                        .child(Icon::new(IconName::ChevronDown).with_size(px(11.))),
                )
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    append_save_menu_items(
                        menu,
                        menu_source.clone(),
                        menu_title.clone(),
                        menu_dir.clone(),
                    )
                })
                .into_any_element()
        } else {
            let click_source = save_source.clone();
            let click_title = save_title.clone();
            let click_dir = save_dir.clone();
            let click_format = click_source.default_format();
            Button::new("image-preview-save")
                .debug_selector(|| "image-preview-save".into())
                .ghost()
                .xsmall()
                .h(px(28.))
                .px_2p5()
                .rounded_full()
                .bg(surfaces.over)
                .border_1()
                .border_color(surfaces.line)
                .icon(Icon::new(gpui::assets::IconName::Download).with_size(px(13.)))
                .label(t("Save As", "另存为"))
                .accessibility_label(t("Save As", "另存为"))
                .tooltip(save_shortcut_tip)
                .on_click(move |_, _, cx| {
                    prompt_save_image(
                        click_source.clone(),
                        click_title.clone(),
                        click_format,
                        click_dir.clone(),
                        cx,
                    );
                })
                .into_any_element()
        };
        let stage_menu_source = save_source;
        let stage_menu_title = save_title;
        let stage_menu_dir = save_dir;
        let reset_tip = if total > 1 {
            t(
                "Reset view (Ctrl+0) · Ctrl+Scroll to zoom, Scroll to switch images, drag to pan",
                "重置视图 (Ctrl+0) · Ctrl+滚轮缩放，滚轮切换上一张/下一张，拖拽可平移",
            )
        } else {
            t(
                "Reset view (Ctrl+0) · Scroll to zoom, drag to pan, double-click to zoom/reset",
                "重置视图 (Ctrl+0) · 滚轮缩放，拖拽平移，双击放大/还原",
            )
        };

        Some(
            div()
                .id("image-preview-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_5()
                .bg(backdrop)
                .occlude()
                .on_scroll(cx.listener(|s, event: &ScrollEvent, w, cx| {
                    cx.stop_propagation();
                    let primary = event.modifiers.control || event.modifiers.platform;
                    let Some(preview) = &mut s.image_preview else {
                        return;
                    };
                    if primary || preview.items.len() == 1 {
                        if let Some(factor) = file_preview::wheel_zoom_factor(event.delta) {
                            let bounds = preview.stage_bounds.get();
                            let (base_w, base_h) = preview.base_size.get();
                            if preview.zoom_at(
                                factor,
                                Some(event.position),
                                bounds,
                                base_w,
                                base_h,
                            ) {
                                cx.notify();
                            }
                        }
                        return;
                    }
                    let step = preview.wheel.feed(
                        event.delta,
                        event.touch_phase,
                        std::time::Instant::now(),
                    );
                    if step != 0 {
                        s.click(Click::StepImagePreview(step), w, cx);
                    }
                }))
                .on_mouse_move(cx.listener(|s, event: &MouseMoveEvent, _, cx| {
                    let Some(preview) = &mut s.image_preview else {
                        return;
                    };
                    let Some((start_pos, start_pan)) = preview.pan_drag else {
                        return;
                    };
                    if event.pressed_button != Some(MouseButton::Left) {
                        preview.pan_drag = None;
                        cx.notify();
                        return;
                    }
                    let dx = f32::from(event.position.x - start_pos.x);
                    let dy = f32::from(event.position.y - start_pos.y);
                    let bounds = preview.stage_bounds.get();
                    let (bw, bh) = preview.base_size.get();
                    if preview.set_pan_clamped(
                        (start_pan.0 + dx, start_pan.1 + dy),
                        bounds,
                        bw,
                        bh,
                    ) {
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|s, _, _, cx| {
                        if let Some(preview) = &mut s.image_preview
                            && preview.pan_drag.take().is_some()
                        {
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| {
                        gpui::base::TextSelection::end(w, cx);
                        cx.stop_propagation();
                        s.click(Click::CloseImagePreview, w, cx);
                    }),
                )
                .child(
                    col()
                        .id("image-preview-card")
                        .role(Role::Dialog)
                        .aria_label(tf!("Image preview · {}", "大图预览 · {}", current.title))
                        .when_some(modal_focus, |d, focus| d.track_focus(&focus))
                        .w(px(modal_w))
                        .h(px(modal_h))
                        .rounded(px(18.))
                        .bg(modal_bg)
                        .border_1()
                        .border_color(surfaces.edge)
                        .shadow(Surfaces::pane_shadow(cx))
                        .overflow_hidden()
                        .on_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                            let k = &event.keystroke;
                            let primary = k.modifiers.control || k.modifiers.platform;
                            let no_alt = !k.modifiers.alt;
                            let Some(preview) = &mut s.image_preview else {
                                return;
                            };
                            let bounds = preview.stage_bounds.get();
                            let (base_w, base_h) = preview.base_size.get();
                            if primary && no_alt && !k.modifiers.shift && k.key.eq_ignore_ascii_case("s") {
                                if let Some(item) = preview.items.get(preview.index) {
                                    let source = item.resolved_save_source();
                                    let format = source.default_format();
                                    let title = item.title.clone();
                                    let dir = s.view.work_dir.clone();
                                    prompt_save_image(source, title, format, dir, cx);
                                }
                                cx.stop_propagation();
                            } else if no_alt && (k.key == "=" || k.key == "+") {
                                if preview.zoom_at(
                                    file_preview::ZOOM_STEP_FACTOR,
                                    None,
                                    bounds,
                                    base_w,
                                    base_h,
                                ) {
                                    cx.notify();
                                }
                                cx.stop_propagation();
                            } else if no_alt && k.key == "-" {
                                if preview.zoom_at(
                                    1.0 / file_preview::ZOOM_STEP_FACTOR,
                                    None,
                                    bounds,
                                    base_w,
                                    base_h,
                                ) {
                                    cx.notify();
                                }
                                cx.stop_propagation();
                            } else if no_alt && k.key == "0" {
                                if preview.zoom.is_zoomed() || preview.pan_drag.is_some() {
                                    preview.reset_view();
                                    cx.notify();
                                }
                                cx.stop_propagation();
                            } else if !primary && no_alt {
                                if preview.items.len() > 1 && preview.zoom.scale <= 1.0 {
                                    match k.key.as_str() {
                                        "left" => {
                                            s.click(Click::StepImagePreview(-1), w, cx);
                                            cx.stop_propagation();
                                        }
                                        "right" => {
                                            s.click(Click::StepImagePreview(1), w, cx);
                                            cx.stop_propagation();
                                        }
                                        _ => {}
                                    }
                                } else {
                                    let step = 72.0;
                                    let delta = match k.key.as_str() {
                                        "up" => Some((0.0, step)),
                                        "down" => Some((0.0, -step)),
                                        "left" => Some((step, 0.0)),
                                        "right" => Some((-step, 0.0)),
                                        _ => None,
                                    };
                                    if let Some((dx, dy)) = delta {
                                        if preview.set_pan_clamped(
                                            (preview.zoom.pan.0 + dx, preview.zoom.pan.1 + dy),
                                            bounds,
                                            base_w,
                                            base_h,
                                        ) {
                                            cx.notify();
                                        }
                                        cx.stop_propagation();
                                    }
                                }
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            row()
                                .h(px(header_h))
                                .px_4()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(surfaces.line)
                                .flex_shrink_0()
                                .child(
                                    row()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .id("image-preview-title")
                                                .min_w_0()
                                                .truncate()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.foreground)
                                                .tooltip(move |w, cx| {
                                                    Tooltip::new(title_tip.clone()).build(w, cx)
                                                })
                                                .child(current.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_2()
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(surfaces.over)
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(format!("{img_w} × {img_h}")),
                                        ),
                                )
                                .child(
                                    row()
                                        .flex_shrink_0()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            row()
                                                .p(px(2.))
                                                .gap_0p5()
                                                .items_center()
                                                .rounded_full()
                                                .bg(surfaces.over)
                                                .border_1()
                                                .border_color(surfaces.line)
                                                .child(
                                                    Button::new("image-preview-zoom-out")
                                                        .ghost()
                                                        .icon(gpui::assets::IconName::Minus)
                                                        .size(px(24.))
                                                        .rounded_full()
                                                        .disabled(!can_zoom_out)
                                                        .accessibility_label(t("Zoom out", "缩小"))
                                                        .tooltip(if total > 1 {
                                                            t(
                                                                "Zoom out (- / Ctrl+Scroll)",
                                                                "缩小 (- / Ctrl+滚轮)",
                                                            )
                                                        } else {
                                                            t("Zoom out (- / Scroll)", "缩小 (- / 滚轮)")
                                                        })
                                                        .on_click(cx.listener(|s, _, _, cx| {
                                                            if let Some(preview) =
                                                                &mut s.image_preview
                                                            {
                                                                let bounds =
                                                                    preview.stage_bounds.get();
                                                                let (bw, bh) =
                                                                    preview.base_size.get();
                                                                if preview.zoom_at(
                                                                    1.0 / file_preview::ZOOM_STEP_FACTOR,
                                                                    None,
                                                                    bounds,
                                                                    bw,
                                                                    bh,
                                                                ) {
                                                                    cx.notify();
                                                                }
                                                            }
                                                        })),
                                                )
                                                .child(
                                                    Button::new("image-preview-zoom-reset")
                                                        .ghost()
                                                        .xsmall()
                                                        .h(px(24.))
                                                        .px_1p5()
                                                        .rounded_full()
                                                        .disabled(!is_zoomed)
                                                        .label(format!("{zoom_percent}%"))
                                                        .accessibility_label(t("Reset zoom", "重置缩放"))
                                                        .tooltip(reset_tip)
                                                        .on_click(cx.listener(|s, _, _, cx| {
                                                            if let Some(preview) =
                                                                &mut s.image_preview
                                                                && (preview.zoom.is_zoomed()
                                                                    || preview.pan_drag.is_some())
                                                            {
                                                                preview.reset_view();
                                                                cx.notify();
                                                            }
                                                        })),
                                                )
                                                .child(
                                                    Button::new("image-preview-zoom-in")
                                                        .ghost()
                                                        .icon(gpui::assets::IconName::Plus)
                                                        .size(px(24.))
                                                        .rounded_full()
                                                        .disabled(!can_zoom_in)
                                                        .accessibility_label(t("Zoom in", "放大"))
                                                        .tooltip(if total > 1 {
                                                            t(
                                                                "Zoom in (+ / Ctrl+Scroll)",
                                                                "放大 (+ / Ctrl+滚轮)",
                                                            )
                                                        } else {
                                                            t("Zoom in (+ / Scroll)", "放大 (+ / 滚轮)")
                                                        })
                                                        .on_click(cx.listener(|s, _, _, cx| {
                                                            if let Some(preview) =
                                                                &mut s.image_preview
                                                            {
                                                                let bounds =
                                                                    preview.stage_bounds.get();
                                                                let (bw, bh) =
                                                                    preview.base_size.get();
                                                                if preview.zoom_at(
                                                                    file_preview::ZOOM_STEP_FACTOR,
                                                                    None,
                                                                    bounds,
                                                                    bw,
                                                                    bh,
                                                                ) {
                                                                    cx.notify();
                                                                }
                                                            }
                                                        })),
                                                ),
                                        )
                                        .when(total > 1, |d| {
                                            d.child(
                                                row()
                                                    .p(px(2.))
                                                    .gap_0p5()
                                                    .items_center()
                                                    .rounded_full()
                                                    .bg(surfaces.over)
                                                    .border_1()
                                                    .border_color(surfaces.line)
                                                    .child(
                                                        Button::new("image-preview-prev")
                                                            .ghost()
                                                            .icon(IconName::ChevronLeft)
                                                            .size(px(24.))
                                                            .rounded_full()
                                                            .accessibility_label(t(
                                                                "Previous image",
                                                                "上一张",
                                                            ))
                                                            .tooltip(t(
                                                                "Previous image (Scroll up)",
                                                                "上一张（滚轮向上）",
                                                            ))
                                                            .on_click(cx.listener(
                                                                |s, _, w, cx| {
                                                                    s.click(
                                                                        Click::StepImagePreview(-1),
                                                                        w,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_1p5()
                                                            .text_xs()
                                                            .text_color(theme.muted_foreground)
                                                            .child(format!(
                                                                "{} / {total}",
                                                                preview.index + 1
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("image-preview-next")
                                                            .ghost()
                                                            .icon(IconName::ChevronRight)
                                                            .size(px(24.))
                                                            .rounded_full()
                                                            .accessibility_label(t(
                                                                "Next image",
                                                                "下一张",
                                                            ))
                                                            .tooltip(t(
                                                                "Next image (Scroll down)",
                                                                "下一张（滚轮向下）",
                                                            ))
                                                            .on_click(cx.listener(
                                                                |s, _, w, cx| {
                                                                    s.click(
                                                                        Click::StepImagePreview(1),
                                                                        w,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                        })
                                        .child(save_button)
                                        .child(
                                            Button::new("image-preview-close")
                                                .ghost()
                                                .icon(gpui::assets::IconName::X)
                                                .size(px(28.))
                                                .rounded(px(8.))
                                                .accessibility_label(t("Close preview", "关闭预览"))
                                                .tooltip(t(
                                                    "Close preview (Esc)",
                                                    "关闭预览（Esc）",
                                                ))
                                                .on_click(cx.listener(|s, _, w, cx| {
                                                    s.click(Click::CloseImagePreview, w, cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("image-preview-stage")
                                .relative()
                                .w(px(stage_w))
                                .h(px(stage_h))
                                .rounded_b(px(17.))
                                .overflow_hidden()
                                .bg(stage_bg)
                                .when(is_grabbing, |d| d.cursor_grabbing())
                                .when(!is_grabbing && can_pan, |d| d.cursor_grab())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|s, event: &MouseDownEvent, w, cx| {
                                        cx.stop_propagation();
                                        let Some(preview) = &mut s.image_preview else {
                                            return;
                                        };
                                        if let Some(focus) = &preview.focus {
                                            focus.focus(w, cx);
                                        }
                                        if event.click_count >= 2 {
                                            let bounds = preview.stage_bounds.get();
                                            let (bw, bh) = preview.base_size.get();
                                            if preview.zoom.is_zoomed() {
                                                preview.reset_view();
                                            } else {
                                                preview.zoom_at(
                                                    2.0,
                                                    Some(event.position),
                                                    bounds,
                                                    bw,
                                                    bh,
                                                );
                                            }
                                            cx.notify();
                                            return;
                                        }
                                        let bounds = preview.stage_bounds.get();
                                        let (bw, bh) = preview.base_size.get();
                                        let (mx, my) = preview_pan_limits(
                                            f32::from(bounds.size.width),
                                            f32::from(bounds.size.height),
                                            bw,
                                            bh,
                                            preview.zoom.scale,
                                        );
                                        if mx > 1.0 || my > 1.0 {
                                            preview.pan_drag =
                                                Some((event.position, preview.zoom.pan));
                                            cx.notify();
                                        }
                                    }),
                                )
                                .child(
                                    gpui::canvas(
                                        move |bounds, _, _| {
                                            stage_bounds_cell.set(bounds);
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                                )
                                .child(
                                    img(current.image.clone())
                                        .absolute()
                                        .left(img_rect.origin.x)
                                        .top(img_rect.origin.y)
                                        .w(img_rect.size.width)
                                        .h(img_rect.size.height)
                                        .object_fit(ObjectFit::Contain)
                                        .with_animation(
                                            ("image-preview-img-fade", preview.index),
                                            Animation::new(Duration::from_millis(130)),
                                            |el, t| {
                                                let ease = 1. - (1. - t).powi(3);
                                                el.opacity(0.35 + 0.65 * ease)
                                            },
                                        ),
                                )
                                .context_menu(move |menu, _, _| {
                                    append_save_menu_items(
                                        menu,
                                        stage_menu_source.clone(),
                                        stage_menu_title.clone(),
                                        stage_menu_dir.clone(),
                                    )
                                }),
                        )
                        .with_animation(
                            "image-preview-card-enter",
                            Animation::new(Duration::from_millis(190)),
                            |el, t| {
                                let ease = 1. - (1. - t).powi(3);
                                el.mt(px(10. * (1. - ease))).opacity(ease)
                            },
                        ),
                )
                .with_animation(
                    "image-preview-backdrop-enter",
                    Animation::new(Duration::from_millis(150)),
                    move |el, t| {
                        let ease = 1. - (1. - t).powi(3);
                        el.bg(backdrop.opacity(backdrop.a * ease))
                    },
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Agent, AttachmentSource, ClipboardItem, Cursor, DraftKind, DynamicImage, GpuiImageFormat,
        ImageFormat, Path, Phase, Store, Workspace, decode_base64, keep, payload, prepare,
        render_image,
    };
    use gpui::{ClipboardEntry, ExternalPaths, Focusable as _, component::input::Paste};
    use image::Rgba;
    use url::Url;

    #[test]
    fn decodes_a_windows_dib_v5_screenshot() {
        let mut dib = vec![0; 124];
        dib[..4].copy_from_slice(&124_u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2_i32.to_le_bytes());
        dib[8..12].copy_from_slice(&(-1_i32).to_le_bytes());
        dib[12..14].copy_from_slice(&1_u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32_u16.to_le_bytes());
        dib[16..20].copy_from_slice(&3_u32.to_le_bytes());
        for (index, mask) in [0x00ff0000_u32, 0x0000ff00, 0x000000ff, 0xff000000]
            .into_iter()
            .enumerate()
        {
            let offset = 40 + index * 4;
            dib[offset..offset + 4].copy_from_slice(&mask.to_le_bytes());
        }
        dib.extend_from_slice(&[0, 0, 255, 255, 0, 255, 0, 255]);
        let dir = tempfile::tempdir().unwrap();
        let (drafts, error) = prepare(vec![AttachmentSource::Bitmap(dib)], dir.path(), 0);
        assert!(error.is_none(), "{error:?}");
        let (attachments, previews) = payload(&drafts);
        assert_eq!(previews.len(), 1);
        let image = &attachments.images[0];
        assert_eq!((image.width, image.height), (2, 1));
        let decoded = image::load_from_memory(&decode_base64(&image.data).unwrap()).unwrap();
        assert_eq!(*decoded.to_rgba8().get_pixel(0, 0), Rgba([255, 0, 0, 255]));
        assert!(render_image(image).is_some());
    }

    #[test]
    fn preview_keeps_full_resolution_up_to_max_edge() {
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(640, 400)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (drafts, error) = prepare(
            vec![AttachmentSource::EncodedImage(
                png.into_inner(),
                ImageFormat::Png,
            )],
            dir.path(),
            0,
        );
        assert!(error.is_none(), "{error:?}");
        let (_, previews) = payload(&drafts);
        let size = previews[0].size(0);
        assert_eq!((u32::from(size.width), u32::from(size.height)), (640, 400));
    }

    #[test]
    fn staged_copy_is_temporary_until_the_message_is_saved() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("说明 [版本#1].txt");
        let directory = root.path().join("attachments");
        let make_draft = || {
            let (drafts, error) =
                prepare(vec![AttachmentSource::File(source.clone())], &directory, 0);
            assert!(error.is_none(), "{error:?}");
            let (attachments, _) = payload(&drafts);
            let staged = Url::parse(&attachments.files[0].uri)
                .unwrap()
                .to_file_path()
                .unwrap();
            (drafts, attachments, staged)
        };
        std::fs::write(&source, "原始内容").unwrap();
        let (drafts, _, staged) = make_draft();
        drop(drafts);
        assert!(!staged.exists());

        let (drafts, attachments, staged) = make_draft();
        keep(drafts);
        std::fs::write(source, "后来修改的内容").unwrap();
        assert_eq!(std::fs::read_to_string(staged).unwrap(), "原始内容");
        assert!(
            attachments
                .prompt_text("请检查")
                .contains(r"说明 \[版本#1\].txt")
        );
        assert!(attachments.prompt_text("").contains("%23"));
    }

    #[gpui::test]
    fn pastes_images_and_files_through_the_chat_input_action(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let selected = root.path().join("报告.txt");
        std::fs::write(&selected, "report").unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(Path::to_path_buf);
            workspace.chats.attachment_dir = root.path().join("attachments");
            workspace
                .chats
                .tasks
                .entry(slug.clone())
                .or_default()
                .core
                .phase = Phase::Idle;
            workspace
        });
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(12, 8)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        cx.update(|w, cx| {
            let input = workspace.read(cx).chats.input.clone();
            input.focus_handle(cx).focus(w, cx);
            cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(
                GpuiImageFormat::Png,
                png.into_inner(),
            )));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        cx.update(|w, cx| {
            cx.write_to_clipboard(ClipboardItem::from(ClipboardEntry::ExternalPaths(
                ExternalPaths(vec![selected].into()),
            )));
            w.dispatch_action(Box::new(Paste), cx);
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("普通文本".into()));
            w.dispatch_action(Box::new(Paste), cx);
        });
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, cx| {
            let drafts = &workspace.chats.tasks[&slug].draft_attachments;
            let [image, file] = drafts.as_slice() else { panic!("expected a pasted image and file") };
            assert!(matches!(&image.kind, DraftKind::Image(image, _) if image.width == 12 && image.height == 8));
            assert!(matches!(&file.kind, DraftKind::File(file, _) if file.name == "报告.txt"));
            assert_eq!(workspace.chats.input.read(cx).value(), "普通文本");
        });
    }

    #[gpui::test]
    fn pastes_images_while_new_session_is_loading(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let slug = store.library.session().unwrap().slug.clone();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.library = store.library.clone();
            workspace.view.work_dir = store.library.directory().map(Path::to_path_buf);
            workspace.chats.attachment_dir = root.path().join("attachments");
            workspace
                .chats
                .tasks
                .entry(slug.clone())
                .or_default()
                .core
                .phase = Phase::Offline;
            workspace
        });

        workspace.read_with(cx, |workspace, _| {
            assert!(workspace.attachment_target().is_none());
        });

        let make_png = |w, h| {
            let mut png = Cursor::new(Vec::new());
            DynamicImage::new_rgb8(w, h)
                .write_to(&mut png, ImageFormat::Png)
                .unwrap();
            png.into_inner()
        };

        for (phase, (w_px, h_px)) in [
            (Phase::Connecting, (10, 6)),
            (Phase::LoadingConfig, (14, 8)),
            (Phase::Saving, (16, 10)),
            (Phase::SwitchingModel, (18, 12)),
            (Phase::SwitchingMode, (20, 14)),
            (Phase::RestoringMode, (22, 16)),
        ] {
            workspace.update(cx, |workspace, cx| {
                workspace.chats.tasks.get_mut(&slug).unwrap().core.phase = phase;
                cx.notify();
            });
            cx.run_until_parked();
            let bytes = make_png(w_px, h_px);
            cx.update(|w, cx| {
                let input = workspace.read(cx).chats.input.clone();
                input.focus_handle(cx).focus(w, cx);
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(
                    GpuiImageFormat::Png,
                    bytes,
                )));
            });
            cx.run_until_parked();
            cx.simulate_keystrokes("ctrl-v");
            cx.run_until_parked();
        }

        workspace.update(cx, |workspace, _| {
            workspace.chats.reset_preserving_drafts(&slug);
            let chat = workspace.chats.tasks.get_mut(&slug).unwrap();
            assert_eq!(chat.core.phase, Phase::Offline);
            chat.core.phase = Phase::Connecting;
        });

        workspace.read_with(cx, |workspace, _| {
            let drafts = &workspace.chats.tasks[&slug].draft_attachments;
            assert_eq!(drafts.len(), 6);
            let sizes: Vec<(u32, u32)> = drafts
                .iter()
                .map(|draft| match &draft.kind {
                    DraftKind::Image(image, _) => (image.width, image.height),
                    _ => panic!("expected pasted image"),
                })
                .collect();
            assert_eq!(
                sizes,
                vec![(10, 6), (14, 8), (16, 10), (18, 12), (20, 14), (22, 16)]
            );
        });
    }

    #[test]
    fn image_preview_zoom_and_drag_pan_clamp_cleanly() {
        use super::{Arc, Frame, ImagePreview, ImagePreviewItem, RenderImage, preview_pan_limits};
        use gpui::{Bounds, point, px, size};

        let img = Arc::new(RenderImage::new([Frame::new(
            image::RgbaImage::from_pixel(200, 100, Rgba([20, 40, 80, 255])),
        )]));
        let mut preview = ImagePreview::new(
            vec![
                ImagePreviewItem::new(img, "Mermaid 流程图", Some((800, 400))).with_fit_stage(true),
            ],
            0,
        );
        let stage = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(600.)));

        // At 100% with an 800x400 diagram inside a 1000x600 stage, dragging is
        // allowed within the stage bounds (100px horizontal, 100px vertical).
        assert_eq!(
            preview_pan_limits(1000., 600., 800., 400., 1.0),
            (100., 100.)
        );
        assert!(preview.set_pan_clamped((60., -40.), stage, 800., 400.));
        assert_eq!(preview.zoom.pan, (60., -40.));
        assert!(preview.set_pan_clamped((500., -500.), stage, 800., 400.));
        assert_eq!(preview.zoom.pan, (100., -100.));

        // Zooming in 2x (1600x800) expands pan range to both edges plus 32px margin.
        assert!(preview.zoom_at(2.0, None, stage, 800., 400.));
        assert_eq!(preview.zoom.percent(), 200);
        let (mx, my) = preview_pan_limits(1000., 600., 800., 400., 2.0);
        assert_eq!((mx, my), (332., 132.));
        assert!(preview.set_pan_clamped((999., -999.), stage, 800., 400.));
        assert_eq!(preview.zoom.pan, (332., -132.));

        // Zooming back to 100% re-centers cleanly.
        assert!(preview.zoom_at(0.5, None, stage, 800., 400.));
        assert_eq!(preview.zoom.percent(), 100);
        assert_eq!(preview.zoom.pan, (0., 0.));

        // Zooming out below 100% still clamps cleanly within stage bounds.
        assert!(preview.zoom_at(0.5, None, stage, 800., 400.));
        assert_eq!(preview.zoom.percent(), 50);
        assert!(preview.set_pan_clamped((200., 150.), stage, 800., 400.));
        assert_eq!(preview.zoom.pan, (200., 150.));
    }

    #[gpui::test]
    fn image_preview_modal_supports_wheel_zoom_and_mouse_drag(cx: &mut gpui::TestAppContext) {
        use super::{Arc, Click, Frame, ImagePreview, ImagePreviewItem, RenderImage};
        use gpui::{
            Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollDelta,
            ScrollEvent, TouchPhase, point, px,
        };

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace
        });

        let img = Arc::new(RenderImage::new([Frame::new(
            image::RgbaImage::from_pixel(1200, 600, Rgba([30, 50, 90, 255])),
        )]));
        workspace.update_in(cx, |ws, w, cx| {
            ws.click(
                Click::OpenImagePreview(ImagePreview::new(
                    vec![
                        ImagePreviewItem::new(img, "Mermaid 流程图", Some((900, 450)))
                            .with_fit_stage(true)
                            .with_drop_on_close(true),
                    ],
                    0,
                )),
                w,
                cx,
            );
        });
        cx.update(|w, cx| w.draw(cx).clear(cx));

        let center = workspace.read_with(cx, |ws, _| {
            let bounds = ws.image_preview.as_ref().unwrap().stage_bounds.get();
            bounds.center()
        });

        // Plain mouse wheel zooms in on a single-diagram preview without requiring Ctrl.
        cx.simulate_event(ScrollEvent {
            position: center,
            delta: ScrollDelta::Lines(point(0.0, 3.0)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
        cx.simulate_event(ScrollEvent {
            position: center,
            delta: ScrollDelta::Lines(point(0.0, 3.0)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
        cx.update(|w, cx| w.draw(cx).clear(cx));

        let zoomed_scale =
            workspace.read_with(cx, |ws, _| ws.image_preview.as_ref().unwrap().zoom.scale);
        assert!(
            zoomed_scale > 1.3,
            "wheel should zoom in, got {zoomed_scale}"
        );

        // Left-button drag pans the zoomed diagram smoothly.
        cx.simulate_event(MouseDownEvent {
            position: center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseMoveEvent {
            position: center + point(px(80.), px(-40.)),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        cx.simulate_event(MouseUpEvent {
            position: center + point(px(80.), px(-40.)),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        cx.update(|w, cx| w.draw(cx).clear(cx));

        let pan = workspace.read_with(cx, |ws, _| ws.image_preview.as_ref().unwrap().zoom.pan);
        assert!(
            pan.0 > 10.0,
            "dragging right should shift diagram pan right, got {pan:?}"
        );

        // Scrolling down zooms back out cleanly.
        for _ in 0..4 {
            cx.simulate_event(ScrollEvent {
                position: center,
                delta: ScrollDelta::Lines(point(0.0, -3.0)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
        }
        cx.update(|w, cx| w.draw(cx).clear(cx));
        let shrunk_scale =
            workspace.read_with(cx, |ws, _| ws.image_preview.as_ref().unwrap().zoom.scale);
        assert!(
            shrunk_scale < 1.0,
            "scrolling down should zoom out below 100%, got {shrunk_scale}"
        );
    }

    #[test]
    fn image_save_as_encodes_render_bgra_and_mermaid_svg_png_cleanly() {
        use super::{
            Arc, Frame, ImageSaveFormat, ImageSaveSource, Path, RenderImage,
            suggested_save_filename,
        };
        use image::{ImageFormat, Rgba};

        // RenderImage holds BGRA8: BGRA(30, 140, 220, 255) == RGB(220, 140, 30).
        let render = Arc::new(RenderImage::new([Frame::new(
            image::RgbaImage::from_pixel(16, 12, Rgba([30, 140, 220, 255])),
        )]));
        let render_src = ImageSaveSource::Render(render);
        assert!(!render_src.supports_svg_export());
        assert_eq!(
            suggested_save_filename("shot:1/2?.png", &render_src, ImageSaveFormat::Original),
            "shot-1-2.png"
        );
        let png_bytes = render_src
            .encode_for_path(Path::new("out.png"), ImageSaveFormat::Png)
            .expect("render image should encode to PNG");
        assert_eq!(image::guess_format(&png_bytes).ok(), Some(ImageFormat::Png));
        let decoded = image::load_from_memory(&png_bytes).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (16, 12));
        assert_eq!(*decoded.get_pixel(0, 0), Rgba([220, 140, 30, 255]));

        // JPEG conversion should flatten alpha cleanly without failing.
        let jpg_bytes = render_src
            .encode_for_path(Path::new("out.jpg"), ImageSaveFormat::Original)
            .expect("render image should convert to JPEG");
        assert_eq!(
            image::guess_format(&jpg_bytes).ok(),
            Some(ImageFormat::Jpeg)
        );

        // Mermaid source supports both opaque-background SVG and high-res PNG export.
        let mermaid_src = ImageSaveSource::Mermaid {
            source: "flowchart TD\n  A[Start] --> B[Done]\n".to_owned(),
            dark: true,
            fallback_svg: Arc::from("<svg/>"),
        };
        assert!(mermaid_src.supports_svg_export());
        assert_eq!(
            suggested_save_filename("Mermaid 流程图", &mermaid_src, ImageSaveFormat::Png),
            "Mermaid 流程图.png"
        );
        assert_eq!(
            suggested_save_filename("Mermaid 流程图.png", &mermaid_src, ImageSaveFormat::Svg),
            "Mermaid 流程图.svg"
        );

        let svg_bytes = mermaid_src
            .encode_for_path(Path::new("chart.svg"), ImageSaveFormat::Svg)
            .expect("mermaid should export SVG");
        let svg_text = std::str::from_utf8(&svg_bytes).expect("exported SVG must be UTF-8");
        assert!(svg_text.contains("<svg"), "expected valid SVG output");
        assert!(
            svg_text.contains("#0F172A"),
            "dark-mode Mermaid export should include opaque dark backdrop"
        );

        let diagram_png = mermaid_src
            .encode_for_path(Path::new("chart.png"), ImageSaveFormat::Png)
            .expect("mermaid should export PNG");
        assert_eq!(
            image::guess_format(&diagram_png).ok(),
            Some(ImageFormat::Png)
        );
        let decoded_diagram = image::load_from_memory(&diagram_png).unwrap().to_rgba8();
        assert!(decoded_diagram.width() > 50 && decoded_diagram.height() > 50);
        assert_eq!(
            decoded_diagram.get_pixel(0, 0)[3],
            255,
            "exported Mermaid PNG should have an opaque background"
        );
    }

    #[gpui::test]
    fn image_preview_modal_renders_save_as_button_for_images_and_mermaid(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{
            Arc, Click, Frame, ImagePreview, ImagePreviewItem, ImageSaveSource, RenderImage,
        };
        use crate::ui::Workspace;
        use image::Rgba;

        cx.update(gpui::init);
        let dir = tempfile::tempdir().unwrap();
        let unavailable_dir = dir.path().join("missing-yi-code-dir");
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace
        });

        let img = Arc::new(RenderImage::new([Frame::new(
            image::RgbaImage::from_pixel(320, 200, Rgba([30, 50, 90, 255])),
        )]));

        // 1. Plain raster image preview shows the Save As button.
        workspace.update_in(cx, |ws, w, cx| {
            ws.click(
                Click::OpenImagePreview(ImagePreview::new(
                    vec![ImagePreviewItem::new(
                        img.clone(),
                        "shot.png",
                        Some((320, 200)),
                    )],
                    0,
                )),
                w,
                cx,
            );
        });
        cx.update(|w, cx| w.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("image-preview-save").is_some(),
            "image preview modal should render Save As button for raster images"
        );

        // 2. Mermaid diagram preview also renders the Save As button (PNG/SVG dropdown).
        workspace.update_in(cx, |ws, w, cx| {
            ws.click(
                Click::OpenImagePreview(ImagePreview::new(
                    vec![
                        ImagePreviewItem::new(img, "Mermaid 流程图", Some((600, 300)))
                            .with_fit_stage(true)
                            .with_save_source(ImageSaveSource::Mermaid {
                                source: "flowchart LR\n  A --> B\n".to_owned(),
                                dark: true,
                                fallback_svg: Arc::from("<svg/>"),
                            }),
                    ],
                    0,
                )),
                w,
                cx,
            );
        });
        cx.update(|w, cx| w.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("image-preview-save").is_some(),
            "image preview modal should render Save As dropdown for Mermaid diagrams"
        );
    }
}
