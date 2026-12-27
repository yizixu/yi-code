use super::{PdfPreview, load_pdf_bytes, pdf_text, render_png_bytes, system_fontdb};
use anyhow::{Context as _, Result, bail, ensure};
use betteroffice_fonts::{FontError, FontFaceHandle, FontProvider, FontSource, LastResortOffice};
use gpui::RenderImage;
use resvg::usvg::fontdb::{Database, Family, ID as FontId, Query, Source, Style, Weight};
use std::{
    collections::HashMap,
    fs,
    io::Read as _,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};
use yi_session::{i18n::t, tf};

const OFFICE_FILE_LIMIT: u64 = 64 * 1024 * 1024;
const SHEET_MAX_DIM: u32 = 3072;
const RENDER_SCALE: f32 = 2.0;
const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

#[derive(Clone, Debug)]
pub struct TextSpan {
    pub text: String,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub break_after: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct PageTextLayer {
    pub spans: Vec<TextSpan>,
}

#[derive(Clone)]
pub enum OfficePreview {
    Word(WordPreview),
    Spreadsheet(SpreadsheetPreview),
    Presentation(PresentationPreview),
}

impl OfficePreview {
    pub fn markdown(&self) -> &str {
        match self {
            Self::Word(word) => &word.markdown,
            Self::Spreadsheet(sheet) => &sheet.markdown,
            Self::Presentation(deck) => &deck.markdown,
        }
    }

    pub fn text_layer(&self) -> Option<&Arc<PageTextLayer>> {
        match self {
            Self::Word(word) => word.text_layer(),
            Self::Spreadsheet(sheet) => Some(&sheet.text_layer),
            Self::Presentation(deck) => Some(&deck.text_layer),
        }
    }
}

#[derive(Clone)]
pub struct WordPreview {
    pub pdf: PdfPreview,
    text_layers: Arc<Vec<Arc<PageTextLayer>>>,
    pub markdown: Arc<str>,
}

impl WordPreview {
    pub fn page(self, index: u32) -> Result<Self> {
        let pdf = self.pdf.page(index)?;
        Ok(Self { pdf, ..self })
    }

    pub fn text_layer(&self) -> Option<&Arc<PageTextLayer>> {
        self.text_layers.get(self.pdf.index as usize)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetTab {
    pub index: u32,
    pub name: String,
}

type SheetCacheEntry = (Option<Arc<RenderImage>>, bool, Arc<PageTextLayer>);

#[derive(Clone)]
pub struct SpreadsheetPreview {
    bytes: Arc<[u8]>,
    pub sheets: Vec<SheetTab>,
    pub active: usize,
    pub image: Option<Arc<RenderImage>>,
    pub truncated: bool,
    pub text_layer: Arc<PageTextLayer>,
    pub markdown: Arc<str>,
    cache: Arc<Mutex<HashMap<usize, SheetCacheEntry>>>,
}

type SlideCacheEntry = (Arc<RenderImage>, Arc<PageTextLayer>);

#[derive(Clone)]
pub struct PresentationPreview {
    bytes: Arc<[u8]>,
    pub index: usize,
    pub count: usize,
    pub image: Arc<RenderImage>,
    pub text_layer: Arc<PageTextLayer>,
    pub markdown: Arc<str>,
    cache: Arc<Mutex<HashMap<usize, SlideCacheEntry>>>,
}

pub(super) fn is_office_extension(extension: &str) -> bool {
    matches!(extension, "docx" | "xlsx" | "pptx" | "doc" | "xls" | "ppt")
}

pub(super) fn read(
    path: &Path,
    extension: &str,
    size: u64,
    prefix: &[u8],
) -> Result<OfficePreview> {
    if matches!(extension, "doc" | "xls" | "ppt") {
        bail!(
            "{}",
            tf!(
                "Legacy binary Office format (.{extension}) is not supported yet. Please open it with the default app.",
                "暂不支持旧版二进制 Office 格式（.{extension}），请使用系统默认应用打开。"
            )
        );
    }
    if prefix.starts_with(&OLE2_MAGIC) {
        bail!(
            "{}",
            t(
                "This document is password-protected. Please open it with the default app.",
                "此文档受密码保护，请使用系统默认应用打开。"
            )
        );
    }
    ensure!(
        size <= OFFICE_FILE_LIMIT,
        "{}",
        t(
            "Office document exceeds the 64 MiB preview limit",
            "Office 文档超过 64 MiB 预览上限"
        )
    );
    ensure_font_source();
    let bytes: Arc<[u8]> = read_bounded_bytes(path, OFFICE_FILE_LIMIT)?.into();
    match extension {
        "docx" => {
            load_docx(&bytes).context(t("Unable to preview Word document", "无法预览 Word 文档"))
        }
        "xlsx" => load_xlsx(bytes).context(t(
            "Unable to preview Excel workbook",
            "无法预览 Excel 工作簿",
        )),
        "pptx" => load_pptx(bytes).context(t(
            "Unable to preview PowerPoint presentation",
            "无法预览 PowerPoint 演示文稿",
        )),
        _ => bail!(
            "{}",
            tf!(
                "Unsupported Office document format (.{extension})",
                "不支持的 Office 文档格式（.{extension}）"
            )
        ),
    }
}

fn read_bounded_bytes(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = fs::File::open(path)
        .context(t("Unable to read Office document", "无法读取 Office 文档"))?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .context(t("Unable to read Office document", "无法读取 Office 文档"))?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{}",
        t(
            "Office document exceeds the 64 MiB preview limit",
            "Office 文档超过 64 MiB 预览上限"
        )
    );
    Ok(bytes)
}

fn load_docx(bytes: &[u8]) -> Result<OfficePreview> {
    let document = betteroffice_docx::Document::open(bytes)
        .context(t("Failed to parse Word document", "Word 文档解析失败"))?;
    let markdown: Arc<str> = document
        .export_markdown(&betteroffice_docx::ExportOptions::new(
            betteroffice_docx::RevisionView::Accepted,
        ))
        .map(|content| strip_anchor_comments(&content.markdown))
        .unwrap_or_default()
        .into();
    let pdf_export = document
        .export_pdf(&betteroffice_docx::PdfOptions::default())
        .context(t("Failed to lay out Word document", "Word 文档排版失败"))?;
    let pdf = load_pdf_bytes(&pdf_export.bytes)
        .context(t("Unable to render Word page", "无法渲染 Word 页面"))?;
    let mut extracted = pdf_text::extract_pdf_text_layers(&pdf_export.bytes);
    extracted.resize_with(pdf.count as usize, PageTextLayer::default);
    let text_layers: Vec<Arc<PageTextLayer>> = extracted.into_iter().map(Arc::new).collect();
    Ok(OfficePreview::Word(WordPreview {
        pdf,
        text_layers: Arc::new(text_layers),
        markdown,
    }))
}

fn open_workbook(bytes: &[u8]) -> Result<betteroffice_xlsx::Workbook> {
    betteroffice_xlsx::Workbook::open_recalculated(
        bytes,
        betteroffice_xlsx::CalculationOptions::default(),
    )
    .or_else(|_| betteroffice_xlsx::Workbook::open(bytes))
    .context(t("Failed to parse Excel workbook", "Excel 工作簿解析失败"))
}

fn load_xlsx(bytes: Arc<[u8]>) -> Result<OfficePreview> {
    let workbook = open_workbook(&bytes)?;
    let markdown: Arc<str> = workbook
        .export_markdown(
            &betteroffice_xlsx::XlsxExportOptions::default(),
            &betteroffice_xlsx::XlsxMarkdownOptions::default(),
        )
        .ok()
        .and_then(Result::ok)
        .map(|exported| strip_anchor_comments(&exported.content.markdown))
        .unwrap_or_default()
        .into();
    let info = workbook
        .sheet_info()
        .context(t("Unable to read worksheet list", "无法读取工作表列表"))?;
    ensure!(
        !info.sheet_names.is_empty(),
        "{}",
        t("Workbook has no worksheets", "工作簿没有工作表")
    );
    let sheets: Vec<SheetTab> = info
        .sheet_names
        .into_iter()
        .enumerate()
        .map(|(idx, name)| SheetTab {
            index: idx as u32,
            name,
        })
        .collect();
    let active = sheets
        .iter()
        .position(|sheet| sheet.index == info.active_sheet.0)
        .unwrap_or(0);
    let (image, truncated, text_layer) = render_sheet_from(&workbook, sheets[active].index)?;
    let mut cache = HashMap::new();
    cache.insert(active, (image.clone(), truncated, text_layer.clone()));
    Ok(OfficePreview::Spreadsheet(SpreadsheetPreview {
        bytes,
        sheets,
        active,
        image,
        truncated,
        text_layer,
        markdown,
        cache: Arc::new(Mutex::new(cache)),
    }))
}

fn load_pptx(bytes: Arc<[u8]>) -> Result<OfficePreview> {
    let presentation = betteroffice_pptx::Presentation::open(&bytes).context(t(
        "Failed to parse PowerPoint presentation",
        "PowerPoint 演示文稿解析失败",
    ))?;
    let markdown: Arc<str> = presentation
        .export_markdown(&betteroffice_pptx::PptxExportOptions::default())
        .ok()
        .and_then(Result::ok)
        .map(|exported| strip_anchor_comments(&exported.content.markdown))
        .unwrap_or_default()
        .into();
    let count = presentation.slides().len();
    ensure!(
        count > 0,
        "{}",
        t("Presentation has no slides", "演示文稿没有幻灯片")
    );
    let (image, text_layer) = render_slide(&presentation, 0)?;
    let mut cache = HashMap::new();
    cache.insert(0, (image.clone(), text_layer.clone()));
    Ok(OfficePreview::Presentation(PresentationPreview {
        bytes,
        index: 0,
        count,
        image,
        text_layer,
        markdown,
        cache: Arc::new(Mutex::new(cache)),
    }))
}

const MAX_CACHED_SLIDES: usize = 16;

impl SpreadsheetPreview {
    pub fn select_sheet(mut self, active: usize) -> Result<Self> {
        ensure!(
            active < self.sheets.len(),
            "{}",
            t("Worksheet index out of range", "工作表索引超出范围")
        );
        self.active = active;
        let cached = self
            .cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&active).cloned());
        if let Some((image, truncated, text_layer)) = cached {
            self.image = image;
            self.truncated = truncated;
            self.text_layer = text_layer;
            return Ok(self);
        }
        ensure_font_source();
        let workbook = open_workbook(&self.bytes)?;
        let (image, truncated, text_layer) =
            render_sheet_from(&workbook, self.sheets[active].index)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(active, (image.clone(), truncated, text_layer.clone()));
        }
        self.image = image;
        self.truncated = truncated;
        self.text_layer = text_layer;
        Ok(self)
    }
}

fn render_sheet_from(
    workbook: &betteroffice_xlsx::Workbook,
    sheet_index: u32,
) -> Result<(Option<Arc<RenderImage>>, bool, Arc<PageTextLayer>)> {
    let sheet_id = betteroffice_xlsx::SheetId(sheet_index);
    let info = workbook.sheet_info_for(sheet_id).ok();
    let truncated = info.as_ref().is_some_and(|info| {
        info.content_width * RENDER_SCALE > SHEET_MAX_DIM as f32
            || info.content_height * RENDER_SCALE > SHEET_MAX_DIM as f32
    });
    let options = betteroffice_xlsx::RenderOptions {
        scale: RENDER_SCALE,
        max_width: Some(SHEET_MAX_DIM),
        max_height: Some(SHEET_MAX_DIM),
        ..Default::default()
    };
    let text_layer = workbook
        .range_png_display_list_for(sheet_id, &options)
        .map(|(list, w, h)| Arc::new(build_xlsx_text_layer(&list, w, h)))
        .unwrap_or_default();
    let rendered = match workbook.render_sheet(sheet_id, &options) {
        Ok(rendered) => rendered,
        Err(error) => {
            if info
                .as_ref()
                .is_some_and(|info| info.content_width <= 0.0 || info.content_height <= 0.0)
            {
                return Ok((None, false, Arc::new(PageTextLayer::default())));
            }
            return Err(error).context(t("Unable to render worksheet", "无法渲染工作表"));
        }
    };
    let image = render_png_bytes(&rendered.bytes)
        .context(t("Unable to decode worksheet image", "无法解码工作表图像"))?;
    Ok((Some(image), truncated, text_layer))
}

impl PresentationPreview {
    pub fn slide(mut self, index: usize) -> Result<Self> {
        ensure!(
            index < self.count,
            "{}",
            t("Slide index out of range", "幻灯片索引超出范围")
        );
        let cached = self
            .cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&index).cloned());
        if let Some((image, text_layer)) = cached {
            self.image = image;
            self.text_layer = text_layer;
            self.index = index;
            return Ok(self);
        }
        ensure_font_source();
        let presentation = betteroffice_pptx::Presentation::open(&self.bytes).context(t(
            "Failed to parse PowerPoint presentation",
            "PowerPoint 演示文稿解析失败",
        ))?;
        let (image, text_layer) = render_slide(&presentation, index)?;
        if let Ok(mut guard) = self.cache.lock() {
            if guard.len() >= MAX_CACHED_SLIDES {
                guard.clear();
            }
            guard.insert(index, (image.clone(), text_layer.clone()));
        }
        self.image = image;
        self.text_layer = text_layer;
        self.index = index;
        Ok(self)
    }
}

fn render_slide(
    presentation: &betteroffice_pptx::Presentation,
    index: usize,
) -> Result<(Arc<RenderImage>, Arc<PageTextLayer>)> {
    let options = betteroffice_pptx::RenderOptions {
        scale: RENDER_SCALE,
        ..Default::default()
    };
    let rendered = presentation
        .render_png(betteroffice_pptx::PngTarget { slide: index }, &options)
        .context(t("Unable to render slide", "无法渲染幻灯片"))?;
    let text_layer = presentation
        .render_slide(index)
        .map(|slide| Arc::new(build_pptx_text_layer(&slide.display_list)))
        .unwrap_or_default();
    let image = render_png_bytes(&rendered.bytes)
        .context(t("Unable to decode slide image", "无法解码幻灯片图像"))?;
    Ok((image, text_layer))
}

fn strip_anchor_comments(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

fn clamp01(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Transitive reading-order sort: sorts strictly by vertical midpoint, groups
/// overlapping horizontal bands, and sorts each band strictly left-to-right.
pub(super) fn sort_spans_into_lines(mut spans: Vec<TextSpan>) -> Vec<Vec<TextSpan>> {
    if spans.is_empty() {
        return Vec::new();
    }
    spans.sort_by(|a, b| {
        let ca = (a.top + a.bottom) * 0.5;
        let cb = (b.top + b.bottom) * 0.5;
        ca.total_cmp(&cb).then_with(|| a.left.total_cmp(&b.left))
    });
    let mut bands: Vec<(f32, f32, Vec<TextSpan>)> = Vec::new();
    for span in spans {
        let cy = (span.top + span.bottom) * 0.5;
        let h = (span.bottom - span.top).max(0.002);
        if let Some((bt, bb, items)) = bands.last_mut() {
            let bh = (*bb - *bt).max(0.002);
            let bcy = (*bt + *bb) * 0.5;
            let overlap = bb.min(span.bottom) - bt.max(span.top);
            let min_h = bh.min(h);
            if overlap >= min_h * 0.35 || (cy - bcy).abs() <= min_h * 0.45 {
                *bt = bt.min(span.top);
                *bb = bb.max(span.bottom);
                items.push(span);
                continue;
            }
        }
        bands.push((span.top, span.bottom, vec![span]));
    }
    bands
        .into_iter()
        .map(|(_, _, mut line)| {
            line.sort_by(|a, b| a.left.total_cmp(&b.left));
            line
        })
        .collect()
}

fn transform_pptx_rect(
    (left, top, right, bottom): (f32, f32, f32, f32),
    (cx, cy): (f32, f32),
    transform: &betteroffice_pptx::Transform,
) -> (f32, f32, f32, f32) {
    if transform.rotation_deg.abs() < 0.01 && !transform.flip_h && !transform.flip_v {
        return (left, top, right, bottom);
    }
    let rad = transform.rotation_deg.to_radians();
    let (sin, cos) = rad.sin_cos();
    let corners = [(left, top), (right, top), (right, bottom), (left, bottom)];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in corners {
        let mut dx = x - cx;
        let mut dy = y - cy;
        if transform.flip_h {
            dx = -dx;
        }
        if transform.flip_v {
            dy = -dy;
        }
        let rx = cx + dx * cos - dy * sin;
        let ry = cy + dx * sin + dy * cos;
        min_x = min_x.min(rx);
        min_y = min_y.min(ry);
        max_x = max_x.max(rx);
        max_y = max_y.max(ry);
    }
    (min_x, min_y, max_x, max_y)
}

fn build_pptx_text_layer(list: &betteroffice_pptx::SurfaceDisplayList) -> PageTextLayer {
    let width = list.width;
    let height = list.height;
    if width <= 0.0 || height <= 0.0 {
        return PageTextLayer::default();
    }
    let mut raw = Vec::new();
    collect_pptx_primitives(&list.primitives, width, height, &mut raw);
    let lines = sort_spans_into_lines(raw);
    let mut spans = Vec::new();
    for mut line in lines {
        let count = line.len();
        for idx in 0..count {
            if idx + 1 == count {
                line[idx].break_after = "\n";
            } else {
                let h = (line[idx].bottom - line[idx].top).max(0.005);
                let gap = line[idx + 1].left - line[idx].right;
                line[idx].break_after = if gap > h * 1.4 {
                    "\t"
                } else if gap > h * 0.22 {
                    " "
                } else {
                    ""
                };
            }
        }
        spans.extend(line);
    }
    PageTextLayer { spans }
}

fn collect_pptx_primitives(
    primitives: &[betteroffice_pptx::Primitive],
    slide_w: f32,
    slide_h: f32,
    out: &mut Vec<TextSpan>,
) {
    for primitive in primitives {
        match primitive {
            betteroffice_pptx::Primitive::TextBox {
                x,
                y,
                w,
                h,
                lines,
                transform,
                ..
            } => {
                let cx = *x + *w * 0.5;
                let cy = *y + *h * 0.5;
                for line in lines {
                    let line_top = line.y;
                    let line_bottom = line.y + line.height.max(1.0);
                    for run in &line.runs {
                        if run.text.is_empty() {
                            continue;
                        }
                        let font_px = run.font_size_px.max(1.0);
                        let run_top = (line.baseline - font_px * 0.85).max(line_top);
                        let run_bottom = (line.baseline + font_px * 0.25).min(line_bottom);
                        let (t, b) = if run_bottom > run_top {
                            (run_top, run_bottom)
                        } else {
                            (line_top, line_bottom)
                        };
                        let (rl, rt, rr, rb) = transform_pptx_rect(
                            (run.x, t, run.x + run.width.max(1.0), b),
                            (cx, cy),
                            transform,
                        );
                        let left = clamp01(rl / slide_w);
                        let top = clamp01(rt / slide_h);
                        let right = clamp01(rr / slide_w);
                        let bottom = clamp01(rb / slide_h);
                        if right > left && bottom > top {
                            out.push(TextSpan {
                                text: run.text.clone(),
                                left,
                                top,
                                right,
                                bottom,
                                break_after: "",
                            });
                        }
                    }
                }
            }
            betteroffice_pptx::Primitive::Table { primitives, .. }
            | betteroffice_pptx::Primitive::Chart { primitives, .. } => {
                collect_pptx_primitives(primitives, slide_w, slide_h, out);
            }
            _ => {}
        }
    }
}

fn estimate_text_visual_units(text: &str) -> f32 {
    text.chars()
        .map(|ch| {
            if ch.is_ascii() {
                match ch {
                    ' ' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' | 'i' | 'l' | 'I' | '1' => 0.55,
                    'W' | 'M' | 'm' | 'w' => 1.25,
                    _ => 0.95,
                }
            } else {
                1.85
            }
        })
        .sum()
}

fn build_xlsx_text_layer(
    list: &betteroffice_xlsx::DisplayList,
    width_px: u32,
    height_px: u32,
) -> PageTextLayer {
    let w = width_px as f32;
    let h = height_px as f32;
    if w <= 0.0 || h <= 0.0 {
        return PageTextLayer::default();
    }
    let mut raw = Vec::new();
    for cmd in &list.commands {
        if let betteroffice_xlsx::DrawCmd::Text {
            x,
            y,
            text,
            font_size,
            clip,
            align,
            wrap,
            ..
        } = cmd
        {
            if text.is_empty() {
                continue;
            }
            let (l, t, r, b) = if wrap.is_some() && clip.w > 0.0 && clip.h > 0.0 {
                (clip.x, clip.y, clip.x + clip.w, clip.y + clip.h)
            } else {
                let font_px = (*font_size * (96.0 / 72.0)).max(10.0);
                let est_w = (estimate_text_visual_units(text) * font_px * 0.56).max(font_px * 0.6);
                let (mut l, mut r) = match align {
                    betteroffice_xlsx::Align::Left => (*x, *x + est_w),
                    betteroffice_xlsx::Align::Center => (*x - est_w * 0.5, *x + est_w * 0.5),
                    betteroffice_xlsx::Align::Right => (*x - est_w, *x),
                };
                let mut t = *y - font_px * 0.85;
                let mut b = *y + font_px * 0.25;
                if clip.w > 0.0 && clip.h > 0.0 {
                    let clip_r = clip.x + clip.w;
                    let clip_b = clip.y + clip.h;
                    l = l.clamp(clip.x, clip_r);
                    r = r.clamp(clip.x, clip_r);
                    t = t.clamp(clip.y, clip_b);
                    b = b.clamp(clip.y, clip_b);
                    if r <= l {
                        l = clip.x;
                        r = clip_r;
                    }
                    if b <= t {
                        t = clip.y;
                        b = clip_b;
                    }
                }
                (l, t, r, b)
            };
            let nl = clamp01(l / w);
            let nt = clamp01(t / h);
            let nr = clamp01(r / w);
            let nb = clamp01(b / h);
            if nr > nl && nb > nt {
                raw.push(TextSpan {
                    text: text.to_string(),
                    left: nl,
                    top: nt,
                    right: nr,
                    bottom: nb,
                    break_after: "",
                });
            }
        }
    }
    let lines = sort_spans_into_lines(raw);
    let mut spans = Vec::new();
    for mut line in lines {
        let count = line.len();
        for (idx, span) in line.iter_mut().enumerate() {
            span.break_after = if idx + 1 == count { "\n" } else { "\t" };
        }
        spans.extend(line);
    }
    PageTextLayer { spans }
}

fn ensure_font_source() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let provider = Arc::new(WindowsSystemFonts::new(system_fontdb()));
        let _ = betteroffice_fonts::set_default_font_source(FontSource::Provider(provider));
    });
}

struct WindowsSystemFonts {
    db: Arc<Database>,
    cache: Arc<Mutex<HashMap<FontId, Arc<[u8]>>>>,
}

impl WindowsSystemFonts {
    fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn face_handle(
        &self,
        requested_family: &str,
        id: FontId,
        bold: bool,
        italic: bool,
    ) -> Option<FontFaceHandle> {
        let face = self.db.face(id)?;
        let source = face.source.clone();
        let face_index = face.index;
        let cache = self.cache.clone();
        Some(FontFaceHandle::new(
            requested_family.to_owned(),
            bold,
            italic,
            move || {
                if let Ok(guard) = cache.lock()
                    && let Some(bytes) = guard.get(&id)
                {
                    return Ok(bytes.to_vec());
                }
                let raw = match &source {
                    Source::File(path) => fs::read(path).map_err(|source| FontError::Io {
                        path: path.clone(),
                        source,
                    }),
                    Source::Binary(data) | Source::SharedFile(_, data) => {
                        Ok(data.as_ref().as_ref().to_vec())
                    }
                }?;
                let unpacked = extract_sfnt_face(raw, face_index)?;
                let shared: Arc<[u8]> = unpacked.into();
                if let Ok(mut guard) = cache.lock() {
                    guard.insert(id, shared.clone());
                }
                Ok(shared.to_vec())
            },
        ))
    }

    fn query_candidates(
        &self,
        requested_family: &str,
        candidates: &[&str],
        bold: bool,
        italic: bool,
        fallback_generic: bool,
    ) -> Option<FontFaceHandle> {
        let mut families: Vec<Family<'_>> = candidates.iter().map(|&n| Family::Name(n)).collect();
        if fallback_generic {
            families.push(Family::SansSerif);
        }
        let query = Query {
            families: &families,
            weight: if bold { Weight::BOLD } else { Weight::NORMAL },
            style: if italic { Style::Italic } else { Style::Normal },
            ..Query::default()
        };
        let id = self.db.query(&query)?;
        self.face_handle(requested_family, id, bold, italic)
    }
}

fn family_aliases(family: &str) -> &'static [&'static str] {
    match family.trim().to_ascii_lowercase().as_str() {
        "微软雅黑" | "microsoft yahei ui" => &["Microsoft YaHei", "DengXian", "SimHei"],
        "宋体" | "新宋体" | "nsimsun" => &["SimSun", "NSimSun", "Microsoft YaHei"],
        "黑体" => &["SimHei", "Microsoft YaHei"],
        "楷体" | "楷体_gb2312" | "kaiti_gb2312" => &["KaiTi", "STKaiti", "SimSun"],
        "仿宋" | "仿宋_gb2312" | "fangsong_gb2312" => &["FangSong", "STFangsong", "SimSun"],
        "等线" | "等线 light" | "dengxian light" => &["DengXian", "Microsoft YaHei"],
        "微软正黑体" => &["Microsoft JhengHei", "Microsoft YaHei"],
        "细明体" | "新细明体" => &["PMingLiU", "MingLiU", "SimSun"],
        "华文宋体" => &["STSong", "SimSun"],
        "华文黑体" => &["STHeiti", "SimHei", "Microsoft YaHei"],
        "华文楷体" => &["STKaiti", "KaiTi"],
        "华文仿宋" => &["STFangsong", "FangSong"],
        "calibri" | "calibri light" | "aptos" | "aptos display" => {
            &["Calibri", "Segoe UI", "Arial"]
        }
        "cambria" | "georgia" => &["Cambria", "Georgia", "Times New Roman"],
        "consolas" | "courier new" => &["Consolas", "Courier New"],
        _ => &[],
    }
}

fn script_fallbacks(script: &str) -> &'static [&'static str] {
    match script {
        "cjk-sc" => &["Microsoft YaHei", "SimSun", "DengXian", "SimHei"],
        "cjk-tc" => &["Microsoft JhengHei", "PMingLiU", "Microsoft YaHei"],
        "cjk-jp" => &["Yu Gothic", "Meiryo", "MS Gothic", "Microsoft YaHei"],
        "cjk-kr" => &["Malgun Gothic", "Microsoft YaHei"],
        "arabic" | "hebrew" => &["Segoe UI", "Arial", "Tahoma"],
        _ => &["Segoe UI", "Microsoft YaHei", "Arial"],
    }
}

impl FontProvider for WindowsSystemFonts {
    fn resolve_family(&self, family: &str, bold: bool, italic: bool) -> Option<FontFaceHandle> {
        let aliases = family_aliases(family);
        let mut names = Vec::with_capacity(1 + aliases.len());
        names.push(family);
        names.extend_from_slice(aliases);
        self.query_candidates(family, &names, bold, italic, false)
    }

    fn resolve_script_fallback(
        &self,
        script: &str,
        bold: bool,
        italic: bool,
    ) -> Option<FontFaceHandle> {
        let candidates = script_fallbacks(script);
        self.query_candidates(candidates[0], candidates, bold, italic, true)
    }

    fn resolve_glyph_fallback(
        &self,
        _family: &str,
        bold: bool,
        italic: bool,
        _office: LastResortOffice,
    ) -> Option<FontFaceHandle> {
        self.query_candidates(
            "Microsoft YaHei",
            &["Microsoft YaHei", "Segoe UI Symbol", "Segoe UI", "Arial"],
            bold,
            italic,
            true,
        )
    }

    fn resolve_last_resort(
        &self,
        _family: &str,
        bold: bool,
        italic: bool,
        _office: LastResortOffice,
    ) -> FontFaceHandle {
        self.query_candidates(
            "Segoe UI",
            &["Segoe UI", "Microsoft YaHei", "Arial", "Tahoma"],
            bold,
            italic,
            true,
        )
        .unwrap_or_else(|| {
            FontFaceHandle::new("Segoe UI", bold, italic, || {
                Err(FontError::InvalidFontData(
                    t("No usable system font found", "未找到可用的系统字体").into(),
                ))
            })
        })
    }
}

/// 将 Windows 常见的 TrueType Collection (`.ttc`) 按 `face_index` 解包为独立的 SFNT (`.ttf`) 字节。
fn extract_sfnt_face(data: Vec<u8>, face_index: u32) -> Result<Vec<u8>, FontError> {
    if !data.starts_with(b"ttcf") {
        return Ok(data);
    }
    let read_u16 = |off: usize| -> Option<u16> {
        Some(u16::from_be_bytes(data.get(off..off + 2)?.try_into().ok()?))
    };
    let read_u32 = |off: usize| -> Option<u32> {
        Some(u32::from_be_bytes(data.get(off..off + 4)?.try_into().ok()?))
    };
    let num_fonts = read_u32(8).ok_or_else(|| {
        FontError::InvalidFontData(t("Incomplete TTC header", "TTC 头部不完整").into())
    })?;
    if num_fonts == 0 {
        return Err(FontError::InvalidFontData(
            t("TTC contains no fonts", "TTC 不包含字体").into(),
        ));
    }
    let idx = (face_index as usize).min(num_fonts as usize - 1);
    let face_off = read_u32(12 + idx * 4).ok_or_else(|| {
        FontError::InvalidFontData(t("Invalid TTC font index", "TTC 字体索引无效").into())
    })? as usize;
    let num_tables = read_u16(face_off + 4).ok_or_else(|| {
        FontError::InvalidFontData(t("Incomplete SFNT table header", "SFNT 表头不完整").into())
    })? as usize;
    let dir_len = 12 + num_tables * 16;
    let header = data.get(face_off..face_off + 12).ok_or_else(|| {
        FontError::InvalidFontData(t("SFNT header out of bounds", "SFNT 头部越界").into())
    })?;
    let mut out = Vec::with_capacity(dir_len + 65536);
    out.extend_from_slice(header);
    let mut table_slices = Vec::with_capacity(num_tables);
    let mut next_offset = dir_len as u32;
    for i in 0..num_tables {
        let rec = face_off + 12 + i * 16;
        let tag = data.get(rec..rec + 4).ok_or_else(|| {
            FontError::InvalidFontData(
                t("SFNT table directory out of bounds", "SFNT 表目录越界").into(),
            )
        })?;
        let checksum = read_u32(rec + 4).ok_or_else(|| {
            FontError::InvalidFontData(t("SFNT checksum out of bounds", "SFNT 校验和越界").into())
        })?;
        let old_off = read_u32(rec + 8).ok_or_else(|| {
            FontError::InvalidFontData(
                t("SFNT table offset out of bounds", "SFNT 表偏移越界").into(),
            )
        })? as usize;
        let len = read_u32(rec + 12).ok_or_else(|| {
            FontError::InvalidFontData(
                t("SFNT table length out of bounds", "SFNT 表长度越界").into(),
            )
        })? as usize;
        let slice = data.get(old_off..old_off + len).ok_or_else(|| {
            FontError::InvalidFontData(t("SFNT table data out of bounds", "SFNT 表数据越界").into())
        })?;
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&next_offset.to_be_bytes());
        out.extend_from_slice(&(len as u32).to_be_bytes());
        let padded = (len + 3) & !3;
        next_offset = next_offset.checked_add(padded as u32).ok_or_else(|| {
            FontError::InvalidFontData(t("SFNT offset overflow", "SFNT 偏移溢出").into())
        })?;
        table_slices.push(slice);
    }
    for slice in table_slices {
        out.extend_from_slice(slice);
        let pad = (4 - (slice.len() % 4)) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = Vec::new();
        // Minimal uncompressed (STORED) ZIP writer for self-contained OOXML test fixtures.
        let mut central = Vec::new();
        for (name, content) in entries {
            let name_bytes = name.as_bytes();
            let data = content.as_bytes();
            let crc = crc32(data);
            let local_offset = buf.len() as u32;
            buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            buf.extend_from_slice(&20u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&crc.to_le_bytes());
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(name_bytes);
            buf.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = buf.len() as u32;
        buf.extend_from_slice(&central);
        let count = entries.len() as u16;
        buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&(central.len() as u32).to_le_bytes());
        buf.extend_from_slice(&cd_offset.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn extracts_standalone_sfnt_face_from_ttc() {
        // Build a synthetic 2-face TTC where face 1 has one 5-byte table "head".
        let mut ttc = Vec::new();
        ttc.extend_from_slice(b"ttcf");
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&2u32.to_be_bytes());
        // face 0 offset = 20, face 1 offset = 48
        ttc.extend_from_slice(&20u32.to_be_bytes());
        ttc.extend_from_slice(&48u32.to_be_bytes());
        // face 0 (28 bytes: 12 header + 16 table record)
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u16.to_be_bytes());
        ttc.extend_from_slice(&[0u8; 6]);
        ttc.extend_from_slice(b"cmap");
        ttc.extend_from_slice(&0u32.to_be_bytes());
        ttc.extend_from_slice(&76u32.to_be_bytes());
        ttc.extend_from_slice(&4u32.to_be_bytes());
        // face 1 at offset 48 (28 bytes)
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u16.to_be_bytes());
        ttc.extend_from_slice(&[0u8; 6]);
        ttc.extend_from_slice(b"head");
        ttc.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        ttc.extend_from_slice(&80u32.to_be_bytes());
        ttc.extend_from_slice(&5u32.to_be_bytes());
        // table data: offset 76 -> 4 bytes for cmap, offset 80 -> 5 bytes for head
        ttc.extend_from_slice(b"CMAP");
        ttc.extend_from_slice(b"HELLO");

        let extracted = extract_sfnt_face(ttc, 1).unwrap();
        assert_eq!(&extracted[0..4], &0x0001_0000u32.to_be_bytes());
        assert_eq!(&extracted[12..16], b"head");
        let new_off = u32::from_be_bytes(extracted[20..24].try_into().unwrap()) as usize;
        assert_eq!(new_off, 28);
        assert_eq!(&extracted[new_off..new_off + 5], b"HELLO");
        // Padded to 4-byte boundary.
        assert_eq!(extracted.len(), 28 + 8);
    }

    #[test]
    fn rejects_legacy_and_encrypted_office_documents_with_clear_messages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let legacy = dir.path().join("legacy.doc");
        fs::write(&legacy, OLE2_MAGIC)?;
        let err = super::super::read(&legacy).err().unwrap();
        assert!(
            err.to_string().contains("Legacy binary Office format"),
            "{err:#}"
        );

        let encrypted = dir.path().join("secret.docx");
        fs::write(&encrypted, OLE2_MAGIC)?;
        let err = super::super::read(&encrypted).err().unwrap();
        assert!(err.to_string().contains("password-protected"), "{err:#}");
        Ok(())
    }

    #[test]
    fn renders_docx_xlsx_and_pptx_end_to_end() -> Result<()> {
        let dir = tempfile::tempdir()?;

        // 1. Multi-page DOCX with colored heading (light/colored text), body paragraph, and 2-column table
        let docx_bytes = make_zip(&[
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
            ),
            (
                "word/document.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:rPr><w:color w:val="99CCFF"/><w:sz w:val="36"/></w:rPr><w:t>浅色标题测试</w:t></w:r></w:p><w:p><w:r><w:t>第一页正文 Hello World</w:t></w:r></w:p><w:tbl><w:tblPr><w:tblW w:w="8000" w:type="dxa"/></w:tblPr><w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid><w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>左列单元</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>右列数据</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:br w:type="page"/><w:t>第二页中文测试</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        ]);
        let docx_path = dir.path().join("demo.docx");
        fs::File::create(&docx_path)?.write_all(&docx_bytes)?;
        match super::super::read(&docx_path)? {
            super::super::Content::Office(OfficePreview::Word(word)) => {
                assert_eq!(word.pdf.count, 2);
                assert_eq!(word.pdf.index, 0);
                assert!(word.markdown.contains("浅色标题测试"));
                assert!(word.markdown.contains("第一页正文"));
                let layer0 = word.text_layer().expect("page 0 text layer");
                let heading = layer0
                    .spans
                    .iter()
                    .find(|s| s.text.contains("浅色标题测试"))
                    .expect("colored heading must be present in text layer");
                let body_cn = layer0
                    .spans
                    .iter()
                    .find(|s| s.text.contains("第一页正文"))
                    .expect("body text present");
                let hello = layer0
                    .spans
                    .iter()
                    .find(|s| s.text == "Hello")
                    .unwrap_or_else(|| {
                        panic!("Hello word separated by space; spans={:#?}", layer0.spans)
                    });
                let world = layer0
                    .spans
                    .iter()
                    .find(|s| s.text == "World")
                    .expect("World word separated by space");
                let left_cell = layer0
                    .spans
                    .iter()
                    .find(|s| s.text == "左列单元")
                    .expect("left table cell present as separate span");
                let right_cell = layer0
                    .spans
                    .iter()
                    .find(|s| s.text == "右列数据")
                    .expect("right table cell present as separate span");
                assert!(
                    heading.bottom <= body_cn.top + 0.01,
                    "heading ({heading:?}) should be strictly above body ({body_cn:?})"
                );
                assert!(
                    body_cn.right < hello.left && hello.right < world.left,
                    "words on body line should be strictly ordered left-to-right"
                );
                assert!(
                    body_cn.bottom <= left_cell.top + 0.01,
                    "body ({body_cn:?}) should be strictly above table ({left_cell:?})"
                );
                assert!(
                    left_cell.right < right_cell.left,
                    "left table cell ({left_cell:?}) should be strictly left of right cell ({right_cell:?})"
                );
                assert!(
                    (left_cell.top - right_cell.top).abs() < 0.02,
                    "table row cells should align vertically"
                );
                assert_eq!(left_cell.break_after, "\t");
                let page2 = word.page(1)?;
                assert_eq!(page2.pdf.index, 1);
                let layer1 = page2.text_layer().expect("page 1 text layer");
                assert!(
                    layer1
                        .spans
                        .iter()
                        .any(|s| s.text.contains("第二页中文测试"))
                );
            }
            _ => bail!("expected Word preview"),
        }

        // 2. Multi-sheet XLSX (with formula + empty second sheet)
        let xlsx_bytes = make_zip(&[
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="汇总" sheetId="1" r:id="rId1"/><sheet name="空白表" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>项目</t></is></c><c r="B1"><v>10</v></c><c r="C1"><f>B1*2</f><v>20</v></c></row></sheetData></worksheet>"#,
            ),
            (
                "xl/worksheets/sheet2.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#,
            ),
        ]);
        let xlsx_path = dir.path().join("demo.xlsx");
        fs::File::create(&xlsx_path)?.write_all(&xlsx_bytes)?;
        match super::super::read(&xlsx_path)? {
            super::super::Content::Office(OfficePreview::Spreadsheet(sheet)) => {
                assert_eq!(sheet.sheets.len(), 2);
                assert_eq!(sheet.sheets[0].name, "汇总");
                assert_eq!(sheet.sheets[1].name, "空白表");
                assert!(sheet.image.is_some());
                assert!(sheet.markdown.contains("项目"));
                assert!(
                    sheet
                        .text_layer
                        .spans
                        .iter()
                        .any(|s| s.text.contains("项目"))
                );
                let second = sheet.select_sheet(1)?;
                assert_eq!(second.active, 1);
            }
            _ => bail!("expected Spreadsheet preview"),
        }

        // 3. Multi-slide PPTX
        let pptx_bytes = make_zip(&[
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slides/slide2.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/></Relationships>"#,
            ),
            (
                "ppt/presentation.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst><p:sldIdLst><p:sldId id="256" r:id="rId2"/><p:sldId id="257" r:id="rId3"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#,
            ),
            (
                "ppt/slideMasters/_rels/slideMaster1.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#,
            ),
            (
                "ppt/slideMasters/slideMaster1.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/><p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst></p:sldMaster>"#,
            ),
            (
                "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/></Relationships>"#,
            ),
            (
                "ppt/slideLayouts/slideLayout1.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld></p:sldLayout>"#,
            ),
            (
                "ppt/slides/_rels/slide1.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#,
            ),
            (
                "ppt/slides/slide1.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="685800" y="685800"/><a:ext cx="8000000" cy="1200000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="zh-CN" sz="2800"/><a:t>第一张幻灯片</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
            ),
            (
                "ppt/slides/_rels/slide2.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#,
            ),
            (
                "ppt/slides/slide2.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="685800" y="685800"/><a:ext cx="8000000" cy="1200000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="zh-CN" sz="2800"/><a:t>第二张幻灯片</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
            ),
        ]);
        let pptx_path = dir.path().join("demo.pptx");
        fs::File::create(&pptx_path)?.write_all(&pptx_bytes)?;
        match super::super::read(&pptx_path)? {
            super::super::Content::Office(OfficePreview::Presentation(deck)) => {
                assert_eq!(deck.count, 2);
                assert_eq!(deck.index, 0);
                assert!(deck.markdown.contains("第一张幻灯片"));
                assert!(
                    deck.text_layer
                        .spans
                        .iter()
                        .any(|s| s.text.contains("第一张幻灯片"))
                );
                let second = deck.slide(1)?;
                assert_eq!(second.index, 1);
                assert!(
                    second
                        .text_layer
                        .spans
                        .iter()
                        .any(|s| s.text.contains("第二张幻灯片"))
                );
            }
            _ => bail!("expected Presentation preview"),
        }

        Ok(())
    }

    #[test]
    fn rejects_oversized_office_files_before_and_during_read() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let small = dir.path().join("sample.docx");
        fs::write(&small, b"123456789")?;

        let err = read(&small, "docx", OFFICE_FILE_LIMIT + 1, b"PK\x03\x04")
            .err()
            .expect("oversized metadata should be rejected");
        assert!(err.to_string().contains("64 MiB"));

        assert_eq!(read_bounded_bytes(&small, 9)?.len(), 9);
        let bounded_err = read_bounded_bytes(&small, 8)
            .expect_err("growing file exceeding limit should be rejected");
        assert!(bounded_err.to_string().contains("64 MiB"));
        Ok(())
    }
}
