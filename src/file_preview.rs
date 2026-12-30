#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::load_pdf;
#[cfg(target_os = "macos")]
pub(crate) use macos::load_pdf_bytes;
#[cfg(target_os = "macos")]
pub use macos::{open_default, reveal};
mod office;
mod pdf_text;
#[cfg(windows)]
mod video;

pub use office::{
    OfficePreview, PageTextLayer, PresentationPreview, SpreadsheetPreview, TextSpan, WordPreview,
};
#[cfg(windows)]
pub use video::VideoPreview;

use anyhow::{Context as _, Result, bail, ensure};
use encoding_rs::{DecoderResult, Encoding, GB18030, UTF_8, UTF_16BE, UTF_16LE};
use gpui::{ClipboardItem, RenderImage};
use image::{DynamicImage, Frame, ImageFormat, ImageReader, Limits};
use resvg::{tiny_skia, usvg};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::SystemTime,
};
#[cfg(windows)]
use std::{
    io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    ptr,
    time::Duration,
};
#[cfg(windows)]
use windows::{
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Graphics::Imaging::BitmapEncoder,
    Storage::{
        StorageFile,
        Streams::{DataReader, DataWriter, InMemoryRandomAccessStream},
    },
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{HRESULT, HSTRING},
};
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{ERROR_WRONG_PASSWORD, GlobalFree},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
            SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::{CF_HDROP, DROPEFFECT_COPY},
    },
    UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems,
        SHParseDisplayName, ShellExecuteExW,
    },
};
use yi_session::i18n::t;

const TEXT_LIMIT: usize = 1024 * 1024;
const HASH_VERIFY_LIMIT: u64 = 256 * 1024;
const COPY_TEXT_LIMIT: usize = 16 * 1024 * 1024;
const IMAGE_FILE_LIMIT: u64 = 64 * 1024 * 1024;
const IMAGE_EDGE: u32 = 3072;
const SVG_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16LeBom,
    Utf16BeBom,
    Gb18030,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextFormat {
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
}

pub enum Content {
    Text {
        text: String,
        truncated: bool,
        format: TextFormat,
    },
    Image(Arc<RenderImage>),
    Pdf(PdfPreview),
    Office(OfficePreview),
    #[cfg(windows)]
    Video(VideoPreview),
    Info {
        size: u64,
        extension: String,
    },
}

#[derive(Clone)]
pub struct PdfPreview {
    #[cfg(windows)]
    document: PdfDocument,
    #[cfg(target_os = "macos")]
    document: Arc<[u8]>,
    pub index: u32,
    pub count: u32,
    pub image: Arc<RenderImage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    #[cfg(windows)]
    pub written: u64,
    #[cfg(windows)]
    pub created: u64,
    #[cfg(windows)]
    pub attributes: u32,
}

impl FileStamp {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(windows)]
            written: metadata.last_write_time(),
            #[cfg(windows)]
            created: metadata.creation_time(),
            #[cfg(windows)]
            attributes: metadata.file_attributes(),
        }
    }

    pub fn of(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        metadata.is_file().then(|| Self::from_metadata(&metadata))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileSignature {
    pub stamp: FileStamp,
    pub content_hash: Option<[u8; 32]>,
}

impl FileSignature {
    pub fn has_changed(&self, path: &Path, verify_hash: bool) -> bool {
        let Some(current_stamp) = FileStamp::of(path) else {
            return true;
        };
        if current_stamp != self.stamp {
            return true;
        }
        if verify_hash
            && current_stamp.len <= HASH_VERIFY_LIMIT
            && let Some(expected_hash) = self.content_hash
            && let Some(current_hash) = hash_small_file(path, HASH_VERIFY_LIMIT)
        {
            return current_hash != expected_hash;
        }
        false
    }
}

pub fn file_changed_since(loaded: Option<FileSignature>, path: &Path, verify_hash: bool) -> bool {
    match loaded {
        Some(sig) => sig.has_changed(path, verify_hash),
        None => FileStamp::of(path).is_some(),
    }
}

fn hash_small_file(path: &Path, limit: u64) -> Option<[u8; 32]> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    Some(Sha256::digest(&bytes).into())
}

pub fn read(path: &Path) -> Result<Content> {
    read_with_signature(path).1
}

pub fn read_with_signature(path: &Path) -> (Option<FileSignature>, Result<Content>) {
    let metadata = match path
        .metadata()
        .context(t("Unable to read file metadata", "无法读取文件信息"))
    {
        Ok(metadata) => metadata,
        Err(err) => return (None, Err(err)),
    };
    if !metadata.is_file() {
        return (
            None,
            Err(anyhow::anyhow!(
                "{}",
                t("Path is not a regular file", "此路径不是普通文件")
            )),
        );
    }
    let stamp = FileStamp::from_metadata(&metadata);
    let mut file = match File::open(path).context(t("Unable to read file", "无法读取文件")) {
        Ok(file) => file,
        Err(err) => {
            return (
                Some(FileSignature {
                    stamp,
                    content_hash: None,
                }),
                Err(err),
            );
        }
    };
    let mut prefix = Vec::new();
    if let Err(err) = (&mut file)
        .take((TEXT_LIMIT + 1) as u64)
        .read_to_end(&mut prefix)
    {
        return (
            Some(FileSignature {
                stamp,
                content_hash: None,
            }),
            Err(err.into()),
        );
    }
    let content_hash = (stamp.len <= HASH_VERIFY_LIMIT && prefix.len() as u64 == stamp.len)
        .then(|| Sha256::digest(&prefix).into());
    let signature = Some(FileSignature {
        stamp,
        content_hash,
    });
    let content = read_opened(path, stamp.len, file, prefix);
    (signature, content)
}

pub(super) fn is_video_extension(extension: &str) -> bool {
    matches!(
        extension,
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "wmv" | "asf"
    )
}

fn read_opened(path: &Path, size: u64, mut file: File, mut prefix: Vec<u8>) -> Result<Content> {
    let extension = extension(path);

    if prefix.starts_with(b"%PDF-") || extension == "pdf" {
        return load_pdf(path)
            .map(Content::Pdf)
            .context(t("Unable to read PDF", "无法读取 PDF"));
    }
    if office::is_office_extension(&extension) {
        return office::read(path, &extension, size, &prefix).map(Content::Office);
    }
    if is_video_extension(&extension) {
        #[cfg(target_os = "macos")]
        return Ok(Content::Info { size, extension });
        #[cfg(windows)]
        return video::open(path).map(Content::Video);
    }
    if let Some(format) = image_format(&prefix, &extension) {
        if format.reading_enabled() {
            ensure!(
                size <= IMAGE_FILE_LIMIT,
                "{}",
                t(
                    "Image exceeds the 64 MiB preview limit",
                    "图片超过 64 MiB 预览上限"
                )
            );
            file.seek(SeekFrom::Start(0))?;
            return raster(file, format)
                .map(Content::Image)
                .context(t("Unable to read image", "无法读取图片"));
        }
        return Ok(Content::Info { size, extension });
    }
    if extension == "svg" {
        ensure!(
            size <= SVG_LIMIT as u64,
            "{}",
            t(
                "SVG exceeds the 2 MiB preview limit",
                "SVG 超过 2 MiB 预览上限"
            )
        );
        file.seek(SeekFrom::Start(0))?;
        let mut data = Vec::new();
        file.take((SVG_LIMIT + 1) as u64).read_to_end(&mut data)?;
        ensure!(
            data.len() <= SVG_LIMIT,
            "{}",
            t(
                "SVG exceeds the 2 MiB preview limit",
                "SVG 超过 2 MiB 预览上限"
            )
        );
        return svg(&data)
            .map(Content::Image)
            .context(t("Unable to read SVG", "无法读取 SVG"));
    }

    let truncated = prefix.len() > TEXT_LIMIT;
    prefix.truncate(TEXT_LIMIT);
    if let Some((text, format)) = text_preview_with_format(&prefix, &extension, truncated) {
        return Ok(Content::Text {
            text,
            truncated,
            format,
        });
    }
    Ok(Content::Info { size, extension })
}

#[cfg(test)]
pub fn write_text(path: &Path, text: &str, format: TextFormat) -> Result<()> {
    write_text_with_signature(path, text, format).map(|_| ())
}

pub fn write_text_with_signature(
    path: &Path,
    text: &str,
    format: TextFormat,
) -> Result<Option<FileSignature>> {
    let normalized = text.replace("\r\n", "\n");
    let content = match format.line_ending {
        LineEnding::Lf => std::borrow::Cow::Borrowed(normalized.as_str()),
        LineEnding::CrLf => std::borrow::Cow::Owned(normalized.replace('\n', "\r\n")),
    };
    let bytes = encode_text(&content, format.encoding);
    std::fs::write(path, &bytes).context(t("Unable to write file", "无法写入文件"))?;
    let signature = FileStamp::of(path).map(|stamp| FileSignature {
        stamp,
        content_hash: (stamp.len <= HASH_VERIFY_LIMIT && bytes.len() as u64 == stamp.len)
            .then(|| Sha256::digest(&bytes).into()),
    });
    Ok(signature)
}

fn encode_text(text: &str, encoding: TextEncoding) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(3 + text.len());
            out.extend_from_slice(b"\xef\xbb\xbf");
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16LeBom => {
            let mut out = Vec::with_capacity(2 + text.len() * 2);
            out.extend_from_slice(b"\xff\xfe");
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf16BeBom => {
            let mut out = Vec::with_capacity(2 + text.len() * 2);
            out.extend_from_slice(b"\xfe\xff");
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            out
        }
        TextEncoding::Gb18030 => {
            let (cow, _, _) = GB18030.encode(text);
            cow.into_owned()
        }
    }
}

#[derive(Clone, Debug)]
pub enum ClipboardPayload {
    Item(ClipboardItem),
    File(PathBuf),
}

pub fn copies_as_file(path: &Path) -> bool {
    let extension = extension(path);
    extension == "pdf" || office::is_office_extension(&extension) || is_video_extension(&extension)
}

pub fn clipboard_file(path: &Path) -> Result<ClipboardPayload> {
    let _ = fs::metadata(path).context(t("Unable to read path metadata", "无法读取路径信息"))?;
    Ok(ClipboardPayload::File(normalize_clipboard_path(path)?))
}

pub fn clipboard_contents(path: &Path) -> Result<ClipboardPayload> {
    let metadata =
        fs::metadata(path).context(t("Unable to read file metadata", "无法读取文件信息"))?;
    if metadata.is_dir() {
        return Ok(ClipboardPayload::File(normalize_clipboard_path(path)?));
    }
    ensure!(
        metadata.is_file(),
        "{}",
        t("Path is not a regular file", "此路径不是普通文件")
    );
    let file = File::open(path).context(t("Unable to read file", "无法读取文件"))?;
    let mut reader = BufReader::new(file);
    let extension = extension(path);
    let prefix = reader.fill_buf()?;
    if prefix.starts_with(b"%PDF-")
        || extension == "pdf"
        || office::is_office_extension(&extension)
        || is_video_extension(&extension)
    {
        return Ok(ClipboardPayload::File(normalize_clipboard_path(path)?));
    }
    if let Some(format) = image_format(prefix, &extension) {
        if !format.reading_enabled() || metadata.len() > IMAGE_FILE_LIMIT {
            return Ok(ClipboardPayload::File(normalize_clipboard_path(path)?));
        }
        let image =
            decode_raster(reader, format).context(t("Unable to read image", "无法读取图片"))?;
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png)?;
        return Ok(ClipboardPayload::Item(ClipboardItem::new_image(
            &gpui::Image::from_bytes(gpui::ImageFormat::Png, png.into_inner()),
        )));
    }
    if metadata.len() > COPY_TEXT_LIMIT as u64 {
        if text_preview(prefix, &extension, true).is_none() {
            return Ok(ClipboardPayload::File(normalize_clipboard_path(path)?));
        }
        bail!(
            "{}",
            t(
                "Text exceeds the 16 MiB copy limit",
                "文本超过 16 MiB 复制上限"
            )
        );
    }
    let mut bytes = Vec::new();
    reader
        .take((COPY_TEXT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > COPY_TEXT_LIMIT {
        if text_preview(&bytes[..bytes.len().min(8192)], &extension, true).is_none() {
            return Ok(ClipboardPayload::File(normalize_clipboard_path(path)?));
        }
        bail!(
            "{}",
            t(
                "Text exceeds the 16 MiB copy limit",
                "文本超过 16 MiB 复制上限"
            )
        );
    }
    match text_preview(&bytes, &extension, false) {
        Some(text) => Ok(ClipboardPayload::Item(ClipboardItem::new_string(text))),
        None => Ok(ClipboardPayload::File(normalize_clipboard_path(path)?)),
    }
}

pub fn write_clipboard_payload(payload: ClipboardPayload, cx: &mut gpui::App) -> Result<()> {
    match payload {
        ClipboardPayload::Item(item) => {
            cx.write_to_clipboard(item);
            Ok(())
        }
        ClipboardPayload::File(path) => {
            #[cfg(any(test, unix))]
            {
                cx.write_to_clipboard(ClipboardItem::from(gpui::ClipboardEntry::ExternalPaths(
                    gpui::ExternalPaths(vec![path].into()),
                )));
                Ok(())
            }
            #[cfg(all(not(test), windows))]
            {
                let _ = cx;
                write_files_to_windows_clipboard(&[path])
            }
        }
    }
}

fn normalize_clipboard_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).context(t("Unable to resolve file path", "无法解析文件路径"))?
    };
    #[cfg(unix)]
    return Ok(absolute);
    #[cfg(windows)]
    let simplified = dunce::simplified(&absolute);
    #[cfg(windows)]
    Ok(PathBuf::from(
        simplified.to_string_lossy().replace('/', "\\"),
    ))
}

#[cfg(windows)]
#[repr(C)]
struct DropFilesHeader {
    p_files: u32,
    pt_x: i32,
    pt_y: i32,
    f_nc: i32,
    f_wide: i32,
}

#[cfg(windows)]
fn build_dropfiles_buffer(paths: &[PathBuf]) -> Result<Vec<u8>> {
    ensure!(
        !paths.is_empty(),
        "{}",
        t("No file path to copy", "没有可复制的文件路径")
    );
    let header_size = size_of::<DropFilesHeader>();
    let header = DropFilesHeader {
        p_files: header_size as u32,
        pt_x: 0,
        pt_y: 0,
        f_nc: 0,
        f_wide: 1,
    };
    let mut wide_len = 1usize; // final terminating NUL
    for path in paths {
        wide_len += path.as_os_str().encode_wide().count() + 1;
    }
    let mut buffer = Vec::with_capacity(header_size + wide_len * size_of::<u16>());
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            (&header as *const DropFilesHeader).cast::<u8>(),
            header_size,
        )
    };
    buffer.extend_from_slice(header_bytes);
    for path in paths {
        for unit in path.as_os_str().encode_wide() {
            buffer.extend_from_slice(&unit.to_le_bytes());
        }
        buffer.extend_from_slice(&0u16.to_le_bytes());
    }
    buffer.extend_from_slice(&0u16.to_le_bytes());
    Ok(buffer)
}

#[cfg_attr(test, allow(dead_code))]
#[cfg(windows)]
fn write_files_to_windows_clipboard(paths: &[PathBuf]) -> Result<()> {
    let dropfiles = build_dropfiles_buffer(paths)?;
    let _guard = open_windows_clipboard()?;
    unsafe {
        ensure!(
            EmptyClipboard() != 0,
            "{}",
            t("Failed to clear clipboard", "清空剪贴板失败")
        );
        set_clipboard_bytes(u32::from(CF_HDROP), &dropfiles)?;
        let format_name: Vec<u16> = "Preferred DropEffect".encode_utf16().chain([0]).collect();
        let drop_effect_format = RegisterClipboardFormatW(format_name.as_ptr());
        if drop_effect_format != 0 {
            let effect = DROPEFFECT_COPY.to_le_bytes();
            let _ = set_clipboard_bytes(drop_effect_format, &effect);
        }
    }
    Ok(())
}

#[cfg_attr(test, allow(dead_code))]
#[cfg(windows)]
struct ClipboardGuard;

#[cfg(windows)]
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
#[cfg(windows)]
fn open_windows_clipboard() -> Result<ClipboardGuard> {
    for attempt in 0..5 {
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            return Ok(ClipboardGuard);
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Err(io::Error::last_os_error()).context(t(
        "Unable to open clipboard. Please try again.",
        "无法打开剪贴板，请重试",
    ))
}

#[cfg_attr(test, allow(dead_code))]
#[cfg(windows)]
unsafe fn set_clipboard_bytes(format: u32, data: &[u8]) -> Result<()> {
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len()) };
    if hmem.is_null() {
        return Err(io::Error::last_os_error()).context(t(
            "Failed to allocate clipboard memory",
            "分配剪贴板内存失败",
        ));
    }
    let locked = unsafe { GlobalLock(hmem).cast::<u8>() };
    if locked.is_null() {
        let err = io::Error::last_os_error();
        unsafe { GlobalFree(hmem) };
        return Err(err).context(t("Failed to lock clipboard memory", "锁定剪贴板内存失败"));
    }
    unsafe {
        ptr::copy_nonoverlapping(data.as_ptr(), locked, data.len());
        GlobalUnlock(hmem);
    }
    if unsafe { SetClipboardData(format, hmem) }.is_null() {
        let err = io::Error::last_os_error();
        unsafe { GlobalFree(hmem) };
        return Err(err).context(t("Failed to write clipboard data", "写入剪贴板数据失败"));
    }
    // SetClipboardData succeeded: Windows now owns `hmem`.
    Ok(())
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn image_format(prefix: &[u8], extension: &str) -> Option<ImageFormat> {
    image::guess_format(prefix)
        .ok()
        .or_else(|| ImageFormat::from_extension(extension))
}

fn text_preview(bytes: &[u8], extension: &str, truncated: bool) -> Option<String> {
    text_preview_with_format(bytes, extension, truncated).map(|(text, _)| text)
}

fn text_preview_with_format(
    bytes: &[u8],
    extension: &str,
    truncated: bool,
) -> Option<(String, TextFormat)> {
    let (encoding, text_encoding, body) = if let Some(body) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        (UTF_8, TextEncoding::Utf8Bom, body)
    } else if let Some(body) = bytes.strip_prefix(b"\xff\xfe") {
        (UTF_16LE, TextEncoding::Utf16LeBom, body)
    } else if let Some(body) = bytes.strip_prefix(b"\xfe\xff") {
        (UTF_16BE, TextEncoding::Utf16BeBom, body)
    } else {
        if let Some(text) = decode_text(UTF_8, bytes, truncated) {
            let line_ending = detect_line_ending(&text);
            return Some((
                text,
                TextFormat {
                    encoding: TextEncoding::Utf8,
                    line_ending,
                },
            ));
        }
        let text = matches!(
            extension,
            "txt"
                | "log"
                | "csv"
                | "tsv"
                | "md"
                | "markdown"
                | "ini"
                | "cfg"
                | "conf"
                | "json"
                | "toml"
                | "yaml"
                | "yml"
                | "xml"
                | "html"
                | "css"
                | "js"
                | "sql"
                | "bat"
                | "cmd"
                | "ps1"
                | "py"
                | "c"
                | "h"
                | "cpp"
        )
        .then(|| decode_text(GB18030, bytes, truncated))
        .flatten()?;
        let line_ending = detect_line_ending(&text);
        return Some((
            text,
            TextFormat {
                encoding: TextEncoding::Gb18030,
                line_ending,
            },
        ));
    };
    let text = decode_text(encoding, body, truncated)?;
    let line_ending = detect_line_ending(&text);
    Some((
        text,
        TextFormat {
            encoding: text_encoding,
            line_ending,
        },
    ))
}

fn detect_line_ending(text: &str) -> LineEnding {
    if text.contains("\r\n") {
        LineEnding::CrLf
    } else {
        LineEnding::Lf
    }
}

fn decode_text(encoding: &'static Encoding, bytes: &[u8], truncated: bool) -> Option<String> {
    let mut text = String::with_capacity(bytes.len() * 3);
    let (result, _) = encoding
        .new_decoder_without_bom_handling()
        .decode_to_string_without_replacement(bytes, &mut text, !truncated);
    (result == DecoderResult::InputEmpty
        && !text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t' | '\u{c}')))
    .then_some(text)
}

fn raster(file: File, format: ImageFormat) -> Result<Arc<RenderImage>> {
    let decoded = decode_raster(BufReader::new(file), format)?;
    let preview = if decoded.width().max(decoded.height()) > IMAGE_EDGE {
        decoded.thumbnail(IMAGE_EDGE, IMAGE_EDGE)
    } else {
        decoded
    };
    Ok(render_image(preview))
}

fn decode_raster(reader: BufReader<File>, format: ImageFormat) -> Result<DynamicImage> {
    let mut reader = ImageReader::with_format(reader, format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

pub(super) fn system_fontdb() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

pub fn render_svg_rgba_sized(data: &[u8], max_scale: f32) -> Result<(image::RgbaImage, f32, f32)> {
    let fontdb = system_fontdb();
    let options = usvg::Options {
        fontdb,
        // 预览 SVG 自身的矢量内容，避免读取文件引用和解码嵌入的位图。
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(data, &options)?;
    let size = tree.size();
    let logical_w = size.width();
    let logical_h = size.height();
    ensure!(
        logical_w.is_finite() && logical_h.is_finite() && logical_w > 0. && logical_h > 0.,
        "{}",
        t("Invalid SVG dimensions", "SVG 尺寸无效")
    );
    let scale = (IMAGE_EDGE as f32 / logical_w.max(logical_h)).min(max_scale);
    let width = (logical_w * scale).ceil().max(1.) as u32;
    let height = (logical_h * scale).ceil().max(1.) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .context(t("Invalid SVG dimensions", "SVG 尺寸无效"))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut rgba = pixmap.take();
    // tiny_skia produces premultiplied RGBA; un-premultiply so standard PNG/image encoders
    // and GPUI BGRA conversion both get accurate straight-alpha channels.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let a = pixel[3];
        if a > 0 && a < 255 {
            let a_u32 = u32::from(a);
            pixel[0] = ((u32::from(pixel[0]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            pixel[1] = ((u32::from(pixel[1]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            pixel[2] = ((u32::from(pixel[2]) * 255 + a_u32 / 2) / a_u32).min(255) as u8;
        }
    }
    let buffer = image::RgbaImage::from_raw(width, height, rgba)
        .context(t("Invalid SVG image", "SVG 图像无效"))?;
    Ok((buffer, logical_w, logical_h))
}

pub fn render_svg_sized(data: &[u8], max_scale: f32) -> Result<(Arc<RenderImage>, f32, f32)> {
    let (mut bgra, logical_w, logical_h) = render_svg_rgba_sized(data, max_scale)?;
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok((
        Arc::new(RenderImage::new([Frame::new(bgra)])),
        logical_w,
        logical_h,
    ))
}

fn svg(data: &[u8]) -> Result<Arc<RenderImage>> {
    render_svg_sized(data, 3.).map(|(image, _, _)| image)
}

pub(super) fn render_png_bytes(bytes: &[u8]) -> Result<Arc<RenderImage>> {
    Ok(render_image(image::load_from_memory_with_format(
        bytes,
        ImageFormat::Png,
    )?))
}

fn render_image(image: DynamicImage) -> Arc<RenderImage> {
    let mut bgra = image.into_rgba8();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(bgra)]))
}

#[cfg(windows)]
pub fn reveal(path: &Path) -> Result<()> {
    let _apartment = WinRtApartment::new()?;
    let path = shell_path(path);
    // cidl 为零时，Shell 会打开父目录并选中完整 PIDL 指向的文件。
    unsafe {
        let mut item = ptr::null_mut();
        HRESULT(SHParseDisplayName(
            path.as_ptr(),
            ptr::null_mut(),
            &mut item,
            0,
            ptr::null_mut(),
        ))
        .ok()?;
        let result = HRESULT(SHOpenFolderAndSelectItems(item, 0, ptr::null(), 0)).ok();
        CoTaskMemFree(item.cast());
        result?;
    }
    Ok(())
}

#[cfg(windows)]
pub fn open_default(path: &Path) -> Result<()> {
    let path = shell_path(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: path.as_ptr(),
        nShow: 1, // SW_SHOWNORMAL
        ..Default::default()
    };
    unsafe {
        HRESULT(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32)).ok()?;
        let result = (ShellExecuteExW(&mut info) == 0).then(io::Error::last_os_error);
        CoUninitialize();
        result.map_or(Ok(()), |error| Err(error.into()))
    }
}

#[cfg(windows)]
fn shell_path(path: &Path) -> Vec<u16> {
    dunce::simplified(path)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect()
}

#[cfg(windows)]
fn load_pdf(path: &Path) -> Result<PdfPreview> {
    const WRONG_PASSWORD: HRESULT = HRESULT::from_win32(ERROR_WRONG_PASSWORD);
    const UNSUPPORTED_ENCRYPTION: HRESULT = HRESULT(0x8004_8040_u32 as i32);
    let _apartment = WinRtApartment::new()?;
    let path = HSTRING::from(dunce::simplified(path).as_os_str());
    let file = StorageFile::GetFileFromPathAsync(&path)?.join()?;
    let document = match PdfDocument::LoadFromFileAsync(&file).and_then(|load| load.join()) {
        Ok(document) => document,
        Err(error) => match error.code() {
            WRONG_PASSWORD => bail!(
                "{}",
                t(
                    "This PDF is password-protected. Please open it in a PDF reader that supports password entry.",
                    "此 PDF 受密码保护，请在支持输入密码的 PDF 阅读器中打开。"
                )
            ),
            UNSUPPORTED_ENCRYPTION => {
                bail!(
                    "{}",
                    t(
                        "Built-in preview does not support this PDF's encryption. Please open it in a PDF reader.",
                        "内置预览不支持此 PDF 的加密方式，请使用 PDF 阅读器打开。"
                    )
                )
            }
            _ => return Err(error.into()),
        },
    };
    let count = document.PageCount()?;
    ensure!(count > 0, "{}", t("PDF has no pages", "PDF 没有页面"));
    let image = render_pdf_page(&document, 0)?;
    Ok(PdfPreview {
        document,
        index: 0,
        count,
        image,
    })
}

#[cfg(windows)]
impl PdfPreview {
    pub fn page(self, index: u32) -> Result<Self> {
        let _apartment = WinRtApartment::new()?;
        let image = render_pdf_page(&self.document, index)
            .context(t("Unable to read PDF page", "无法读取 PDF 页面"))?;
        Ok(Self {
            index,
            image,
            ..self
        })
    }
}

#[cfg(windows)]
pub(super) fn load_pdf_bytes(bytes: &[u8]) -> Result<PdfPreview> {
    let _apartment = WinRtApartment::new()?;
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    let _ = writer.DetachStream()?;
    stream.Seek(0)?;
    let document = PdfDocument::LoadFromStreamAsync(&stream)?.join()?;
    let count = document.PageCount()?;
    ensure!(count > 0, "{}", t("PDF has no pages", "PDF 没有页面"));
    let image = render_pdf_page(&document, 0)?;
    Ok(PdfPreview {
        document,
        index: 0,
        count,
        image,
    })
}

#[cfg(windows)]
fn render_pdf_page(document: &PdfDocument, index: u32) -> Result<Arc<RenderImage>> {
    let page = document.GetPage(index)?;
    let size = page.Size()?;
    let options = PdfPageRenderOptions::new()?;
    let scale = 1800. / size.Width.max(size.Height);
    options.SetDestinationWidth((size.Width * scale).max(1.) as u32)?;
    options.SetDestinationHeight((size.Height * scale).max(1.) as u32)?;
    options.SetBitmapEncoderId(BitmapEncoder::PngEncoderId()?)?;

    let stream = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&stream, &options)?
        .join()?;
    let len = u32::try_from(stream.Size()?)?;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    ensure!(
        reader.LoadAsync(len)?.join()? == len,
        "{}",
        t("Incomplete PDF page image", "PDF 页面图像不完整")
    );
    let mut bytes = vec![0; len as usize];
    reader.ReadBytes(&mut bytes)?;
    render_png_bytes(&bytes)
}

#[cfg(windows)]
struct WinRtApartment;

#[cfg(windows)]
impl WinRtApartment {
    fn new() -> Result<Self> {
        // 预览在后台线程执行，每次调用独立初始化 WinRT。
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

#[cfg(windows)]
impl Drop for WinRtApartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ClipboardPayload, Content, LineEnding, TextEncoding, TextFormat, clipboard_contents,
        clipboard_file, copies_as_file, file_changed_since, read, read_with_signature, write_text,
        write_text_with_signature,
    };
    #[cfg(windows)]
    use super::{DropFilesHeader, build_dropfiles_buffer};
    use gpui::ClipboardEntry;
    use image::{DynamicImage, ImageFormat};
    use std::{fs, path::PathBuf};

    #[test]
    fn clipboard_contents_copies_video_pdf_office_binary_and_dir_as_file() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;

        let mp4 = dir.path().join("seam-60.mp4");
        fs::write(&mp4, b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom")?;
        assert!(copies_as_file(&mp4));
        match clipboard_contents(&mp4)? {
            ClipboardPayload::File(path) => {
                assert!(path.is_absolute());
                assert!(!path.to_string_lossy().starts_with(r"\\?\"));
                assert_eq!(
                    path.file_name().and_then(|n| n.to_str()),
                    Some("seam-60.mp4")
                );
            }
            ClipboardPayload::Item(_) => panic!("expected file clipboard payload for video"),
        }

        let pdf = dir.path().join("doc.pdf");
        fs::write(&pdf, b"%PDF-1.7\n")?;
        assert!(copies_as_file(&pdf));
        assert!(matches!(
            clipboard_contents(&pdf)?,
            ClipboardPayload::File(_)
        ));

        let bin = dir.path().join("archive.bin");
        fs::write(&bin, [0u8, 1, 2, 3, 255, 254, 0, 7])?;
        assert!(!copies_as_file(&bin));
        assert!(matches!(
            clipboard_contents(&bin)?,
            ClipboardPayload::File(_)
        ));

        let sub = dir.path().join("artifacts");
        fs::create_dir(&sub)?;
        assert!(matches!(
            clipboard_contents(&sub)?,
            ClipboardPayload::File(_)
        ));
        assert!(matches!(clipboard_file(&sub)?, ClipboardPayload::File(_)));

        let txt = dir.path().join("hello.txt");
        fs::write(&txt, "你好世界\n")?;
        assert!(!copies_as_file(&txt));
        match clipboard_contents(&txt)? {
            ClipboardPayload::Item(item) => {
                assert_eq!(item.text().as_deref(), Some("你好世界\n"));
            }
            ClipboardPayload::File(_) => panic!("expected text clipboard payload"),
        }

        let png = dir.path().join("sample.png");
        DynamicImage::new_rgb8(4, 4).save_with_format(&png, ImageFormat::Png)?;
        match clipboard_contents(&png)? {
            ClipboardPayload::Item(item) => {
                assert!(matches!(item.entries(), [ClipboardEntry::Image(_)]));
            }
            ClipboardPayload::File(_) => panic!("expected image clipboard payload"),
        }

        Ok(())
    }

    #[test]
    #[cfg(windows)]
    fn build_dropfiles_buffer_encodes_utf16_header_and_double_nul() -> anyhow::Result<()> {
        let path = PathBuf::from(r"D:\code\yi-code\artifacts\seam-60.mp4");
        let buf = build_dropfiles_buffer(std::slice::from_ref(&path))?;
        assert_eq!(size_of::<DropFilesHeader>(), 20);
        assert_eq!(u32::from_le_bytes(buf[0..4].try_into()?), 20);
        assert_eq!(i32::from_le_bytes(buf[16..20].try_into()?), 1);

        let words: Vec<u16> = buf[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        let expected: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain([0, 0])
            .collect();
        assert_eq!(words, expected);
        Ok(())
    }

    #[test]
    fn read_and_write_text_preserves_encoding_bom_and_line_endings() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;

        // 1. UTF-8 CRLF preserves CRLF even when editor supplies LF text.
        let crlf_path = dir.path().join("crlf.rs");
        fs::write(&crlf_path, b"fn a() {}\r\nfn b() {}\r\n")?;
        let Content::Text {
            text,
            truncated,
            format,
        } = read(&crlf_path)?
        else {
            panic!("expected text content");
        };
        assert!(!truncated);
        assert_eq!(
            format,
            TextFormat {
                encoding: TextEncoding::Utf8,
                line_ending: LineEnding::CrLf,
            }
        );
        assert_eq!(text, "fn a() {}\r\nfn b() {}\r\n");
        write_text(&crlf_path, "fn a() {}\nfn c() {}\n", format)?;
        assert_eq!(fs::read(&crlf_path)?, b"fn a() {}\r\nfn c() {}\r\n");

        // 2. UTF-8 BOM preserves BOM and LF.
        let bom_path = dir.path().join("bom.txt");
        fs::write(&bom_path, "\u{feff}你好\n世界".as_bytes())?;
        let Content::Text { format, .. } = read(&bom_path)? else {
            panic!("expected text content");
        };
        assert_eq!(format.encoding, TextEncoding::Utf8Bom);
        assert_eq!(format.line_ending, LineEnding::Lf);
        write_text(&bom_path, "已修改\n世界", format)?;
        assert_eq!(fs::read(&bom_path)?, "\u{feff}已修改\n世界".as_bytes());

        // 3. UTF-16LE BOM preserves encoding and CRLF.
        let utf16_path = dir.path().join("utf16.txt");
        let mut raw = vec![0xFF, 0xFE];
        for unit in "第一行\r\n第二行".encode_utf16() {
            raw.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&utf16_path, &raw)?;
        let Content::Text { text, format, .. } = read(&utf16_path)? else {
            panic!("expected text content");
        };
        assert_eq!(text, "第一行\r\n第二行");
        assert_eq!(format.encoding, TextEncoding::Utf16LeBom);
        assert_eq!(format.line_ending, LineEnding::CrLf);
        write_text(&utf16_path, "第一行\n第三行", format)?;
        let Content::Text { text: reloaded, .. } = read(&utf16_path)? else {
            panic!("expected reloaded text");
        };
        assert_eq!(reloaded, "第一行\r\n第三行");

        // 4. GB18030 preserves GB18030 bytes.
        let gb_path = dir.path().join("gb.txt");
        let (encoded, _, _) = encoding_rs::GB18030.encode("中文配置\r\n第二行");
        fs::write(&gb_path, encoded.as_ref())?;
        let Content::Text { text, format, .. } = read(&gb_path)? else {
            panic!("expected gb18030 text");
        };
        assert_eq!(text, "中文配置\r\n第二行");
        assert_eq!(format.encoding, TextEncoding::Gb18030);
        write_text(&gb_path, "中文配置\n已保存", format)?;
        let saved_bytes = fs::read(&gb_path)?;
        let (expected, _, _) = encoding_rs::GB18030.encode("中文配置\r\n已保存");
        assert_eq!(saved_bytes, expected.as_ref());

        // 5. Empty text file is readable and editable.
        let empty_path = dir.path().join("empty.rs");
        fs::write(&empty_path, b"")?;
        let Content::Text {
            text,
            truncated,
            format,
        } = read(&empty_path)?
        else {
            panic!("expected empty text");
        };
        assert!(text.is_empty());
        assert!(!truncated);
        write_text(&empty_path, "fn main() {}\n", format)?;
        assert_eq!(fs::read_to_string(&empty_path)?, "fn main() {}\n");

        Ok(())
    }

    #[test]
    fn file_signature_detects_same_size_overwrite_deletion_and_recreation() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("note.md");
        fs::write(&path, "aaa")?;

        let (sig, content) = read_with_signature(&path);
        assert!(sig.is_some());
        let Content::Text { text, format, .. } = content? else {
            panic!("expected text content");
        };
        assert_eq!(text, "aaa");
        assert!(!file_changed_since(sig, &path, true));

        // Same-length immediate overwrite (may share the same filesystem timestamp tick).
        fs::write(&path, "bbb")?;
        assert!(file_changed_since(sig, &path, true));

        // Self-save returns the exact matching signature so it does not trigger a reload.
        let saved_sig = write_text_with_signature(&path, "ccc", format)?;
        assert!(saved_sig.is_some());
        assert!(!file_changed_since(saved_sig, &path, true));

        // Deletion is detected; once loaded as missing (None), staying missing does not loop.
        fs::remove_file(&path)?;
        assert!(file_changed_since(saved_sig, &path, true));
        let (missing_sig, missing_res) = read_with_signature(&path);
        assert!(missing_sig.is_none());
        assert!(missing_res.is_err());
        assert!(!file_changed_since(missing_sig, &path, true));

        // Recreating the file is detected immediately.
        fs::write(&path, "restored")?;
        assert!(file_changed_since(missing_sig, &path, true));

        Ok(())
    }
}
