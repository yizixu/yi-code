use super::{PdfPreview, load_pdf_bytes, render_png_bytes, system_fontdb};
use anyhow::{Context as _, Result, bail, ensure};
use betteroffice_fonts::{FontError, FontFaceHandle, FontProvider, FontSource, LastResortOffice};
use gpui::RenderImage;
use resvg::usvg::fontdb::{Database, Family, ID as FontId, Query, Source, Style, Weight};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

const OFFICE_FILE_LIMIT: u64 = 64 * 1024 * 1024;
const SHEET_MAX_DIM: u32 = 3072;
const RENDER_SCALE: f32 = 2.0;
const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

#[derive(Clone)]
pub enum OfficePreview {
    Word(PdfPreview),
    Spreadsheet(SpreadsheetPreview),
    Presentation(PresentationPreview),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetTab {
    pub index: u32,
    pub name: String,
}

#[derive(Clone)]
pub struct SpreadsheetPreview {
    bytes: Arc<[u8]>,
    pub sheets: Vec<SheetTab>,
    pub active: usize,
    pub image: Option<Arc<RenderImage>>,
    pub truncated: bool,
    cache: Arc<Mutex<HashMap<usize, (Option<Arc<RenderImage>>, bool)>>>,
}

#[derive(Clone)]
pub struct PresentationPreview {
    bytes: Arc<[u8]>,
    pub index: usize,
    pub count: usize,
    pub image: Arc<RenderImage>,
    cache: Arc<Mutex<HashMap<usize, Arc<RenderImage>>>>,
}

pub(super) fn is_office_extension(extension: &str) -> bool {
    matches!(
        extension,
        "docx" | "xlsx" | "pptx" | "doc" | "xls" | "ppt"
    )
}

pub(super) fn read(path: &Path, extension: &str, size: u64, prefix: &[u8]) -> Result<OfficePreview> {
    if matches!(extension, "doc" | "xls" | "ppt") {
        bail!("暂不支持旧版二进制 Office 格式（.{extension}），请使用系统默认应用打开。");
    }
    if prefix.starts_with(&OLE2_MAGIC) {
        bail!("此文档受密码保护，请使用系统默认应用打开。");
    }
    ensure!(size <= OFFICE_FILE_LIMIT, "Office 文档超过 64 MiB 预览上限");
    ensure_font_source();
    let bytes: Arc<[u8]> = fs::read(path).context("无法读取 Office 文档")?.into();
    match extension {
        "docx" => load_docx(&bytes).context("无法预览 Word 文档"),
        "xlsx" => load_xlsx(bytes).context("无法预览 Excel 工作簿"),
        "pptx" => load_pptx(bytes).context("无法预览 PowerPoint 演示文稿"),
        _ => bail!("不支持的 Office 文档格式（.{extension}）"),
    }
}

fn load_docx(bytes: &[u8]) -> Result<OfficePreview> {
    let document = betteroffice_docx::Document::open(bytes).context("Word 文档解析失败")?;
    let exported = document
        .export_pdf(&betteroffice_docx::PdfOptions::default())
        .context("Word 文档排版失败")?;
    let pdf = load_pdf_bytes(&exported.bytes).context("无法渲染 Word 页面")?;
    Ok(OfficePreview::Word(pdf))
}

fn open_workbook(bytes: &[u8]) -> Result<betteroffice_xlsx::Workbook> {
    betteroffice_xlsx::Workbook::open_recalculated(
        bytes,
        betteroffice_xlsx::CalculationOptions::default(),
    )
    .or_else(|_| betteroffice_xlsx::Workbook::open(bytes))
    .context("Excel 工作簿解析失败")
}

fn load_xlsx(bytes: Arc<[u8]>) -> Result<OfficePreview> {
    let workbook = open_workbook(&bytes)?;
    let info = workbook.sheet_info().context("无法读取工作表列表")?;
    ensure!(!info.sheet_names.is_empty(), "工作簿没有工作表");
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
    let (image, truncated) = render_sheet_from(&workbook, sheets[active].index)?;
    let mut cache = HashMap::new();
    cache.insert(active, (image.clone(), truncated));
    Ok(OfficePreview::Spreadsheet(SpreadsheetPreview {
        bytes,
        sheets,
        active,
        image,
        truncated,
        cache: Arc::new(Mutex::new(cache)),
    }))
}

fn load_pptx(bytes: Arc<[u8]>) -> Result<OfficePreview> {
    let presentation =
        betteroffice_pptx::Presentation::open(&bytes).context("PowerPoint 演示文稿解析失败")?;
    let count = presentation.slides().len();
    ensure!(count > 0, "演示文稿没有幻灯片");
    let image = render_slide(&presentation, 0)?;
    let mut cache = HashMap::new();
    cache.insert(0, image.clone());
    Ok(OfficePreview::Presentation(PresentationPreview {
        bytes,
        index: 0,
        count,
        image,
        cache: Arc::new(Mutex::new(cache)),
    }))
}

const MAX_CACHED_SLIDES: usize = 16;

impl SpreadsheetPreview {
    pub fn select_sheet(mut self, active: usize) -> Result<Self> {
        ensure!(active < self.sheets.len(), "工作表索引超出范围");
        self.active = active;
        let cached = self
            .cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&active).cloned());
        if let Some((image, truncated)) = cached {
            self.image = image;
            self.truncated = truncated;
            return Ok(self);
        }
        ensure_font_source();
        let workbook = open_workbook(&self.bytes)?;
        let (image, truncated) = render_sheet_from(&workbook, self.sheets[active].index)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(active, (image.clone(), truncated));
        }
        self.image = image;
        self.truncated = truncated;
        Ok(self)
    }
}

fn render_sheet_from(
    workbook: &betteroffice_xlsx::Workbook,
    sheet_index: u32,
) -> Result<(Option<Arc<RenderImage>>, bool)> {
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
    let rendered = match workbook.render_sheet(sheet_id, &options) {
        Ok(rendered) => rendered,
        Err(error) => {
            if info
                .as_ref()
                .is_some_and(|info| info.content_width <= 0.0 || info.content_height <= 0.0)
            {
                return Ok((None, false));
            }
            return Err(error).context("无法渲染工作表");
        }
    };
    let image = render_png_bytes(&rendered.bytes).context("无法解码工作表图像")?;
    Ok((Some(image), truncated))
}

impl PresentationPreview {
    pub fn slide(mut self, index: usize) -> Result<Self> {
        ensure!(index < self.count, "幻灯片索引超出范围");
        let cached = self
            .cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&index).cloned());
        if let Some(image) = cached {
            self.image = image;
            self.index = index;
            return Ok(self);
        }
        ensure_font_source();
        let presentation = betteroffice_pptx::Presentation::open(&self.bytes)
            .context("PowerPoint 演示文稿解析失败")?;
        let image = render_slide(&presentation, index)?;
        if let Ok(mut guard) = self.cache.lock() {
            if guard.len() >= MAX_CACHED_SLIDES {
                guard.clear();
            }
            guard.insert(index, image.clone());
        }
        self.image = image;
        self.index = index;
        Ok(self)
    }
}

fn render_slide(
    presentation: &betteroffice_pptx::Presentation,
    index: usize,
) -> Result<Arc<RenderImage>> {
    let options = betteroffice_pptx::RenderOptions {
        scale: RENDER_SCALE,
        ..Default::default()
    };
    let rendered = presentation
        .render_png(betteroffice_pptx::PngTarget { slide: index }, &options)
        .context("无法渲染幻灯片")?;
    render_png_bytes(&rendered.bytes).context("无法解码幻灯片图像")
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
        "calibri" | "calibri light" | "aptos" | "aptos display" => &["Calibri", "Segoe UI", "Arial"],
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
                Err(FontError::InvalidFontData("未找到可用的系统字体".into()))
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
    let num_fonts = read_u32(8).ok_or_else(|| FontError::InvalidFontData("TTC 头部不完整".into()))?;
    if num_fonts == 0 {
        return Err(FontError::InvalidFontData("TTC 不包含字体".into()));
    }
    let idx = (face_index as usize).min(num_fonts as usize - 1);
    let face_off = read_u32(12 + idx * 4)
        .ok_or_else(|| FontError::InvalidFontData("TTC 字体索引无效".into()))?
        as usize;
    let num_tables = read_u16(face_off + 4)
        .ok_or_else(|| FontError::InvalidFontData("SFNT 表头不完整".into()))?
        as usize;
    let dir_len = 12 + num_tables * 16;
    let header = data
        .get(face_off..face_off + 12)
        .ok_or_else(|| FontError::InvalidFontData("SFNT 头部越界".into()))?;
    let mut out = Vec::with_capacity(dir_len + 65536);
    out.extend_from_slice(header);
    let mut table_slices = Vec::with_capacity(num_tables);
    let mut next_offset = dir_len as u32;
    for i in 0..num_tables {
        let rec = face_off + 12 + i * 16;
        let tag = data
            .get(rec..rec + 4)
            .ok_or_else(|| FontError::InvalidFontData("SFNT 表目录越界".into()))?;
        let checksum =
            read_u32(rec + 4).ok_or_else(|| FontError::InvalidFontData("SFNT 校验和越界".into()))?;
        let old_off = read_u32(rec + 8)
            .ok_or_else(|| FontError::InvalidFontData("SFNT 表偏移越界".into()))?
            as usize;
        let len = read_u32(rec + 12)
            .ok_or_else(|| FontError::InvalidFontData("SFNT 表长度越界".into()))?
            as usize;
        let slice = data
            .get(old_off..old_off + len)
            .ok_or_else(|| FontError::InvalidFontData("SFNT 表数据越界".into()))?;
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&next_offset.to_be_bytes());
        out.extend_from_slice(&(len as u32).to_be_bytes());
        let padded = (len + 3) & !3;
        next_offset = next_offset
            .checked_add(padded as u32)
            .ok_or_else(|| FontError::InvalidFontData("SFNT 偏移溢出".into()))?;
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
        assert!(err.to_string().contains("旧版二进制 Office 格式"), "{err:#}");

        let encrypted = dir.path().join("secret.docx");
        fs::write(&encrypted, OLE2_MAGIC)?;
        let err = super::super::read(&encrypted).err().unwrap();
        assert!(err.to_string().contains("受密码保护"), "{err:#}");
        Ok(())
    }

    #[test]
    fn renders_docx_xlsx_and_pptx_end_to_end() -> Result<()> {
        let dir = tempfile::tempdir()?;

        // 1. Multi-page DOCX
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
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>第一页中文测试</w:t></w:r></w:p><w:p><w:r><w:br w:type="page"/><w:t>第二页中文测试</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        ]);
        let docx_path = dir.path().join("demo.docx");
        fs::File::create(&docx_path)?.write_all(&docx_bytes)?;
        match super::super::read(&docx_path)? {
            super::super::Content::Office(OfficePreview::Word(pdf)) => {
                assert_eq!(pdf.count, 2);
                assert_eq!(pdf.index, 0);
                let page2 = pdf.page(1)?;
                assert_eq!(page2.index, 1);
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
                let second = deck.slide(1)?;
                assert_eq!(second.index, 1);
            }
            _ => bail!("expected Presentation preview"),
        }

        Ok(())
    }
}
