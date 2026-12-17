mod office;
mod video;

pub use office::{OfficePreview, PresentationPreview, SpreadsheetPreview};
pub use video::VideoPreview;

use anyhow::{Context as _, Result, bail, ensure};
use encoding_rs::{DecoderResult, Encoding, GB18030, UTF_8, UTF_16BE, UTF_16LE};
use gpui::{ClipboardItem, RenderImage};
use image::{DynamicImage, Frame, ImageFormat, ImageReader, Limits};
use resvg::{tiny_skia, usvg};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::{Arc, OnceLock},
};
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
use windows_sys::Win32::{
    Foundation::ERROR_WRONG_PASSWORD,
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems,
        SHParseDisplayName, ShellExecuteExW,
    },
};

const TEXT_LIMIT: usize = 256 * 1024;
const COPY_TEXT_LIMIT: usize = 16 * 1024 * 1024;
const IMAGE_FILE_LIMIT: u64 = 64 * 1024 * 1024;
const IMAGE_EDGE: u32 = 3072;
const SVG_LIMIT: usize = 2 * 1024 * 1024;

pub enum Content {
    Text { text: String, truncated: bool },
    Image(Arc<RenderImage>),
    Pdf(PdfPreview),
    Office(OfficePreview),
    Video(VideoPreview),
    Info { size: u64, extension: String },
}

#[derive(Clone)]
pub struct PdfPreview {
    document: PdfDocument,
    pub index: u32,
    pub count: u32,
    pub image: Arc<RenderImage>,
}

pub fn read(path: &Path) -> Result<Content> {
    let metadata = path.metadata().context("无法读取文件信息")?;
    ensure!(metadata.is_file(), "此路径不是普通文件");
    let size = metadata.len();
    let mut file = File::open(path).context("无法读取文件")?;
    let mut prefix = Vec::new();
    (&mut file)
        .take((TEXT_LIMIT + 1) as u64)
        .read_to_end(&mut prefix)?;
    let extension = extension(path);

    if prefix.starts_with(b"%PDF-") || extension == "pdf" {
        return load_pdf(path).map(Content::Pdf).context("无法读取 PDF");
    }
    if office::is_office_extension(&extension) {
        return office::read(path, &extension, size, &prefix).map(Content::Office);
    }
    if video::is_video_extension(&extension) {
        return video::open(path).map(Content::Video);
    }
    if let Some(format) = image_format(&prefix, &extension) {
        if format.reading_enabled() {
            ensure!(size <= IMAGE_FILE_LIMIT, "图片超过 64 MiB 预览上限");
            file.seek(SeekFrom::Start(0))?;
            return raster(file, format)
                .map(Content::Image)
                .context("无法读取图片");
        }
        return Ok(Content::Info { size, extension });
    }
    if extension == "svg" {
        ensure!(size <= SVG_LIMIT as u64, "SVG 超过 2 MiB 预览上限");
        file.seek(SeekFrom::Start(0))?;
        let mut data = Vec::new();
        file.take((SVG_LIMIT + 1) as u64).read_to_end(&mut data)?;
        ensure!(data.len() <= SVG_LIMIT, "SVG 超过 2 MiB 预览上限");
        return svg(&data).map(Content::Image).context("无法读取 SVG");
    }

    let truncated = prefix.len() > TEXT_LIMIT;
    prefix.truncate(TEXT_LIMIT);
    if let Some(text) = text_preview(&prefix, &extension, truncated) {
        return Ok(Content::Text { text, truncated });
    }
    Ok(Content::Info { size, extension })
}

pub fn clipboard_contents(path: &Path) -> Result<ClipboardItem> {
    let file = File::open(path).context("无法读取文件")?;
    let metadata = file.metadata().context("无法读取文件信息")?;
    ensure!(metadata.is_file(), "此路径不是普通文件");
    let mut reader = BufReader::new(file);
    let extension = extension(path);
    let prefix = reader.fill_buf()?;
    if prefix.starts_with(b"%PDF-")
        || extension == "pdf"
        || office::is_office_extension(&extension)
        || video::is_video_extension(&extension)
    {
        bail!("此文件不支持复制内容");
    }
    if let Some(format) = image_format(prefix, &extension) {
        ensure!(format.reading_enabled(), "此图片格式不支持复制内容");
        ensure!(
            metadata.len() <= IMAGE_FILE_LIMIT,
            "图片超过 64 MiB 复制上限"
        );
        let image = decode_raster(reader, format).context("无法读取图片")?;
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png)?;
        return Ok(ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png.into_inner(),
        )));
    }
    let mut bytes = Vec::new();
    reader
        .take((COPY_TEXT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= COPY_TEXT_LIMIT, "文本超过 16 MiB 复制上限");
    let text = text_preview(&bytes, &extension, false).context("此文件不支持复制内容")?;
    Ok(ClipboardItem::new_string(text))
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
    let (encoding, bytes) = if let Some(bytes) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        (UTF_8, bytes)
    } else if let Some(bytes) = bytes.strip_prefix(b"\xff\xfe") {
        (UTF_16LE, bytes)
    } else if let Some(bytes) = bytes.strip_prefix(b"\xfe\xff") {
        (UTF_16BE, bytes)
    } else {
        return decode_text(UTF_8, bytes, truncated).or_else(|| {
            matches!(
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
            .flatten()
        });
    };
    decode_text(encoding, bytes, truncated)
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

pub fn render_svg_sized(data: &[u8], max_scale: f32) -> Result<(Arc<RenderImage>, f32, f32)> {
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
        "SVG 尺寸无效"
    );
    let scale = (IMAGE_EDGE as f32 / logical_w.max(logical_h)).min(max_scale);
    let width = (logical_w * scale).ceil().max(1.) as u32;
    let height = (logical_h * scale).ceil().max(1.) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width, height).context("SVG 尺寸无效")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut bgra = pixmap.take();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        gpui::swap_rgba_pa_to_bgra(pixel);
    }
    let buffer = image::RgbaImage::from_raw(width, height, bgra).context("SVG 图像无效")?;
    Ok((Arc::new(RenderImage::new([Frame::new(buffer)])), logical_w, logical_h))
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

fn shell_path(path: &Path) -> Vec<u16> {
    dunce::simplified(path)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect()
}

fn load_pdf(path: &Path) -> Result<PdfPreview> {
    const WRONG_PASSWORD: HRESULT = HRESULT::from_win32(ERROR_WRONG_PASSWORD);
    const UNSUPPORTED_ENCRYPTION: HRESULT = HRESULT(0x8004_8040_u32 as i32);
    let _apartment = WinRtApartment::new()?;
    let path = HSTRING::from(dunce::simplified(path).as_os_str());
    let file = StorageFile::GetFileFromPathAsync(&path)?.join()?;
    let document = match PdfDocument::LoadFromFileAsync(&file).and_then(|load| load.join()) {
        Ok(document) => document,
        Err(error) => match error.code() {
            WRONG_PASSWORD => bail!("此 PDF 受密码保护，请在支持输入密码的 PDF 阅读器中打开。"),
            UNSUPPORTED_ENCRYPTION => {
                bail!("内置预览不支持此 PDF 的加密方式，请使用 PDF 阅读器打开。")
            }
            _ => return Err(error.into()),
        },
    };
    let count = document.PageCount()?;
    ensure!(count > 0, "PDF 没有页面");
    let image = render_pdf_page(&document, 0)?;
    Ok(PdfPreview {
        document,
        index: 0,
        count,
        image,
    })
}

impl PdfPreview {
    pub fn page(self, index: u32) -> Result<Self> {
        let _apartment = WinRtApartment::new()?;
        let image = render_pdf_page(&self.document, index).context("无法读取 PDF 页面")?;
        Ok(Self {
            index,
            image,
            ..self
        })
    }
}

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
    ensure!(count > 0, "PDF 没有页面");
    let image = render_pdf_page(&document, 0)?;
    Ok(PdfPreview {
        document,
        index: 0,
        count,
        image,
    })
}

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
    ensure!(reader.LoadAsync(len)?.join()? == len, "PDF 页面图像不完整");
    let mut bytes = vec![0; len as usize];
    reader.ReadBytes(&mut bytes)?;
    render_png_bytes(&bytes)
}

struct WinRtApartment;

impl WinRtApartment {
    fn new() -> Result<Self> {
        // 预览在后台线程执行，每次调用独立初始化 WinRT。
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

impl Drop for WinRtApartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}
