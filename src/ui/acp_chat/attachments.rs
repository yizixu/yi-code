use super::composer::{decode_base64, encode_base64};
use super::*;
use crate::attachment::{Attachments, ContextAttachment, FileAttachment, ImageAttachment};
use anyhow::{Context as _, Result, anyhow, ensure};
use gpui::{ClipboardEntry, ClipboardItem, ImageFormat as GpuiImageFormat, RenderImage};
use image::{
    DynamicImage, Frame, ImageDecoder, ImageFormat, ImageReader, Limits, codecs::bmp::BmpDecoder,
    imageops::FilterType,
};
use std::{
    fs::File,
    io::{self, BufReader, Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempDir;
use url::Url;
use uuid::Uuid;

const MAX_ATTACHMENTS: usize = 8;
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_BITMAP_BYTES: usize = 128 * 1024 * 1024;
const MAX_IMAGE_EDGE: u32 = 2048;

pub(super) struct DraftAttachment {
    pub(super) id: Uuid,
    pub(super) kind: DraftKind,
}

#[derive(Clone)]
pub(in crate::ui) struct ImagePreviewItem {
    pub(in crate::ui) image: Arc<RenderImage>,
    pub(in crate::ui) title: String,
    pub(in crate::ui) dimensions: Option<(u32, u32)>,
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
        _ => return Err(anyhow!("剪贴板里的图片格式无法读取，请保存成文件后添加")),
    };
    ensure!(
        image.bytes().len() as u64 <= MAX_FILE_BYTES,
        "剪贴板图片超过 20 MiB"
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
            "无法读取剪贴板，请重试"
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
            ensure!(size <= MAX_BITMAP_BYTES, "剪贴板位图超过 128 MiB");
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
        if existing + drafts.len() >= MAX_ATTACHMENTS {
            errors.push(format!("每条消息最多添加 {MAX_ATTACHMENTS} 个附件"));
            break;
        }
        let paste_name = || format!("粘贴图片-{}.png", existing + drafts.len() + 1);
        let result = match source {
            AttachmentSource::File(path) => {
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                prepare_file(&path, directory).with_context(|| format!("无法添加「{name}」"))
            }
            AttachmentSource::EncodedImage(bytes, format) => decode(Cursor::new(bytes), format)
                .and_then(|image| prepare_image(paste_name(), image))
                .context("无法解码剪贴板图片"),
            AttachmentSource::Bitmap(bytes) => decode_bitmap(&bytes)
                .and_then(|image| prepare_image(paste_name(), image))
                .context("无法解码剪贴板位图"),
            AttachmentSource::Context(ctx) => Ok(DraftKind::Context(ctx)),
        };
        match result {
            Ok(draft) => drafts.push(DraftAttachment::new(draft)),
            Err(error) => errors.push(format!("{error:#}")),
        }
    }
    (drafts, (!errors.is_empty()).then(|| errors.join("\n")))
}

fn prepare_file(path: &Path, directory: &Path) -> Result<DraftKind> {
    ensure!(path.is_file(), "请选择文件");
    let filename = path.file_name().context("无法获得文件名")?;
    let name = filename.to_string_lossy().into_owned();
    let file = File::open(path)?;
    ensure!(file.metadata()?.len() <= MAX_FILE_BYTES, "文件超过 20 MiB");

    let reader = BufReader::new(file);
    if let Some(format) = ImageFormat::from_path(path).ok().filter(|format| {
        matches!(
            format,
            ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::WebP
                | ImageFormat::Gif
                | ImageFormat::Bmp
                | ImageFormat::Tiff
                | ImageFormat::Ico
        )
    }) {
        return prepare_image(name, decode(reader, format)?);
    }

    std::fs::create_dir_all(directory)?;
    let dir = tempfile::tempdir_in(directory)?;
    let destination = dir.path().join(filename);
    let mut output = File::create_new(&destination)?;
    let size = io::copy(&mut reader.take(MAX_FILE_BYTES + 1), &mut output)?;
    ensure!(size <= MAX_FILE_BYTES, "文件超过 20 MiB");
    output.flush()?;
    let path = dunce::canonicalize(destination)?;
    let uri = Url::from_file_path(path).map_err(|_| anyhow!("无法生成附件链接"))?;
    Ok(DraftKind::File(
        FileAttachment {
            name,
            uri: uri.into(),
        },
        Some(dir),
    ))
}

pub(super) fn render_image(attachment: &ImageAttachment) -> Option<Arc<RenderImage>> {
    let bytes = decode_base64(&attachment.data)?;
    let image = decode_message_image(&bytes, &attachment.mime_type)?;
    Some(preview(&image))
}

pub(super) fn read_message_image(
    mime_type: String,
    data: String,
) -> Option<(ImageAttachment, Arc<RenderImage>)> {
    let bytes = decode_base64(&data)?;
    let image = decode_message_image(&bytes, &mime_type)?;
    Some((
        ImageAttachment {
            name: "历史图片".into(),
            mime_type,
            data,
            width: image.width(),
            height: image.height(),
        },
        preview(&image),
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
        preview(&image),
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

fn prepare_image(name: String, image: DynamicImage) -> Result<DraftKind> {
    let image = if image.width() > MAX_IMAGE_EDGE || image.height() > MAX_IMAGE_EDGE {
        image.resize(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, FilterType::CatmullRom)
    } else {
        image
    };
    let mut png = Cursor::new(Vec::new());
    image
        .write_to(&mut png, ImageFormat::Png)
        .context("无法编码 PNG 图片")?;
    Ok(DraftKind::Image(
        ImageAttachment {
            name,
            mime_type: "image/png".into(),
            data: encode_base64(png.get_ref()),
            width: image.width(),
            height: image.height(),
        },
        preview(&image),
    ))
}

fn preview(image: &DynamicImage) -> Arc<RenderImage> {
    let mut bgra = if image.width() > MAX_IMAGE_EDGE || image.height() > MAX_IMAGE_EDGE {
        image
            .resize(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, FilterType::CatmullRom)
            .into_rgba8()
    } else {
        image.to_rgba8()
    };
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(bgra)]))
}

fn image_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(512 * 1024 * 1024);
    limits
}

fn decode<R: io::BufRead + io::Seek>(reader: R, format: ImageFormat) -> Result<DynamicImage> {
    let mut reader = ImageReader::with_format(reader, format);
    reader.limits(image_limits());
    Ok(reader.decode()?)
}

fn decode_bitmap(bytes: &[u8]) -> Result<DynamicImage> {
    let header = bytes.get(..4).context("剪贴板位图缺少文件头")?;
    let header_size = u32::from_le_bytes(header.try_into().unwrap());
    if matches!(header_size, 108 | 124) {
        let header = bytes
            .get(..header_size as usize)
            .context("剪贴板位图的文件头不完整")?;
        let depth = u16::from_le_bytes(header[14..16].try_into().unwrap());
        let colors = match u32::from_le_bytes(header[32..36].try_into().unwrap()) {
            0 if depth <= 8 => 1 << depth,
            count => count,
        };
        // The RGB masks of a packed V4/V5 bitmap are inside its header.
        // Supplying the pixel offset avoids the decoder assuming extra masks.
        let offset = 14 + u64::from(header_size) + u64::from(colors) * 4;
        let size = 14 + bytes.len() as u64;
        ensure!(offset < size, "剪贴板位图缺少像素数据");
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
            && self.settings.can_use_provider(task.agent)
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
        let (slug, _) = self.attachment_target().ok_or("请先打开可用的会话")?;
        let chat = self.chats.tasks.get_mut(&slug).ok_or("请先连接会话")?;
        if chat.attachment_import.is_some() {
            return Err("正在添加其他附件，请稍后重试");
        }
        let drafts = &mut chat.draft_attachments;
        let previous = drafts.iter_mut().find(|item| {
            matches!(&item.kind, DraftKind::Context(c) if c.label.starts_with(system_flow::LABEL_PREFIX))
        });
        if let Some(draft) = previous {
            draft.kind = DraftKind::Context(context.clone());
        } else {
            if drafts.len() >= MAX_ATTACHMENTS {
                return Err("附件已满，请移除一个附件后再带入流程");
            }
            drafts.push(DraftAttachment::new(DraftKind::Context(context.clone())));
        }
        chat.attachment_error = None;
        self.chats.input.update(cx, |input, cx| {
            let existing = input.value();
            if !existing.contains(system_flow::INSTRUCTION) {
                let merged = browser_pane::merge_composer_text(&existing, system_flow::INSTRUCTION);
                input.set_value(merged, window, cx);
            }
            input.focus(window, cx);
        });
        self.persist_active_draft(cx);
        Ok(format!("已将{}带入会话框", context.label))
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
            "标注".to_owned()
        } else {
            context.label.trim().to_owned()
        };
        let full_text = browser_pane::merge_composer_text(&context.content, &comment);
        if let Some(group_id) = self.view.library.active_group() {
            let existing = self.groups.input.read(cx).value().to_string();
            let merged = browser_pane::merge_composer_text(&existing, &full_text);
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
            if let Some(bytes) = screenshot_png {
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(
                    GpuiImageFormat::Png,
                    bytes,
                )));
                return Ok(format!(
                    "已将{label}带入群聊输入框（选区截图已复制到剪贴板）"
                ));
            }
            return Ok(format!("已将{label}带入群聊输入框"));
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
                    format!("已将{label}与截图带入会话框")
                } else {
                    format!("已将{label}带入会话框")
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
                return Ok(format!("已将{label}带入会话框（选区截图已复制到剪贴板）"));
            }
            return Ok(format!("已将{label}带入会话框"));
        }

        Err("请先打开或新建一个会话后再带入")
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
            prompt: Some("添加附件".into()),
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
            chat.attachment_error = Some("正在添加附件，请稍候".into());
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

    pub(super) fn draft_attachment(
        &self,
        draft: &DraftAttachment,
        slug: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = draft.id;
        let slug = slug.to_owned();
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let name = match &draft.kind {
            DraftKind::Image(image, _) => &image.name,
            DraftKind::File(file, _) => &file.name,
            DraftKind::Context(ctx) => &ctx.label,
        };
        let remove_label = format!("移除附件 · {name}");
        match &draft.kind {
            DraftKind::Image(image, preview) => {
                let tip = format!("{name}（{}×{}）· 点击查看大图", image.width, image.height);
                let remove_slug = slug.clone();
                let preview_slug = slug.clone();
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
                                let Some(chat) = s.chats.tasks.get(&preview_slug) else {
                                    return;
                                };
                                let mut items = Vec::new();
                                let mut active_index = 0usize;
                                for item in &chat.draft_attachments {
                                    if let DraftKind::Image(img_meta, render) = &item.kind {
                                        if item.id == preview_id {
                                            active_index = items.len();
                                        }
                                        items.push(ImagePreviewItem {
                                            image: render.clone(),
                                            title: img_meta.name.clone(),
                                            dimensions: Some((img_meta.width, img_meta.height)),
                                        });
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
                            .tooltip(|w, cx| Tooltip::new("移除附件").build(w, cx))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(chat) = s.chats.tasks.get_mut(&remove_slug) {
                                    chat.draft_attachments
                                        .retain(|attachment| attachment.id != id);
                                    chat.attachment_error = None;
                                    cx.notify();
                                }
                            }))
                            .child(Icon::new(gpui::assets::IconName::X).with_size(px(10.))),
                    )
                    .into_any_element()
            }
            DraftKind::File(..) => {
                let tip = name.clone();
                let remove_slug = slug.clone();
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
                            .tooltip(|w, cx| Tooltip::new("移除附件").build(w, cx))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(chat) = s.chats.tasks.get_mut(&remove_slug) {
                                    chat.draft_attachments
                                        .retain(|attachment| attachment.id != id);
                                    chat.attachment_error = None;
                                    cx.notify();
                                }
                            }))
                            .child(Icon::new(gpui::assets::IconName::X).with_size(px(11.))),
                    )
                    .into_any_element()
            }
            DraftKind::Context(ctx) => {
                let tip = ctx.content.clone();
                let label = ctx.label.clone();
                let summary = ctx.summary.trim().to_owned();
                let icon = if label == "网页标注" {
                    IconName::Globe
                } else {
                    IconName::FileText
                };
                let remove_slug = slug.clone();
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
                            .tooltip(|w, cx| Tooltip::new("移除标注引用").build(w, cx))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(chat) = s.chats.tasks.get_mut(&remove_slug) {
                                    chat.draft_attachments
                                        .retain(|attachment| attachment.id != id);
                                    chat.attachment_error = None;
                                    cx.notify();
                                }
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
        let scale_factor = window.scale_factor().max(1.0);
        let logical_w = (img_w.max(1)) as f32 / scale_factor;
        let logical_h = (img_h.max(1)) as f32 / scale_factor;
        let fit_scale = (avail_w / logical_w).min(avail_h / logical_h).min(1.0);
        let draw_w = (logical_w * fit_scale).max(1.0);
        let draw_h = (logical_h * fit_scale).max(1.0);
        preview.base_size.set((draw_w, draw_h));
        let stage_local = Bounds::new(point(px(0.), px(0.)), size(px(stage_w), px(stage_h)));
        let img_rect = preview
            .zoom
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
        let can_pan = preview.zoom.scale > 1.0;
        let is_grabbing = preview.pan_drag.is_some();
        let modal_focus = preview.focus.clone();
        let title_tip = current.title.clone();
        let reset_tip = if total > 1 {
            "重置缩放 (Ctrl+0) · Ctrl+滚轮缩放，滚轮切换上一张/下一张"
        } else {
            "重置缩放 (Ctrl+0) · Ctrl+滚轮缩放，放大后可拖拽平移"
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
                    if primary {
                        if let Some(factor) = file_preview::wheel_zoom_factor(event.delta)
                            && let Some(preview) = &mut s.image_preview
                        {
                            let bounds = preview.stage_bounds.get();
                            let (base_w, base_h) = preview.base_size.get();
                            if preview.zoom.zoom_at(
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
                    let Some(preview) = &mut s.image_preview else {
                        return;
                    };
                    if preview.items.len() > 1 {
                        let step = preview.wheel.feed(
                            event.delta,
                            event.touch_phase,
                            std::time::Instant::now(),
                        );
                        if step != 0 {
                            s.click(Click::StepImagePreview(step), w, cx);
                        }
                    } else if preview.zoom.scale > 1.0 {
                        let (dx, dy) = match event.delta {
                            ScrollDelta::Lines(lines) => (lines.x * 40.0, lines.y * 40.0),
                            ScrollDelta::Pixels(pixels) => {
                                (f32::from(pixels.x), f32::from(pixels.y))
                            }
                        };
                        let (px_x, px_y) = if event.modifiers.shift {
                            (if dy != 0.0 { dy } else { dx }, 0.0)
                        } else {
                            (dx, dy)
                        };
                        let bounds = preview.stage_bounds.get();
                        let (base_w, base_h) = preview.base_size.get();
                        if preview.zoom.set_pan_clamped(
                            (preview.zoom.pan.0 + px_x, preview.zoom.pan.1 + px_y),
                            bounds,
                            base_w,
                            base_h,
                        ) {
                            cx.notify();
                        }
                    }
                }))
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
                        .aria_label(format!("大图预览 · {}", current.title))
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
                            if no_alt && (k.key == "=" || k.key == "+") {
                                if preview.zoom.zoom_at(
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
                                if preview.zoom.zoom_at(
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
                                if preview.zoom.scale > 1.0 {
                                    let step = 72.0;
                                    let delta = match k.key.as_str() {
                                        "up" => Some((0.0, step)),
                                        "down" => Some((0.0, -step)),
                                        "left" => Some((step, 0.0)),
                                        "right" => Some((-step, 0.0)),
                                        _ => None,
                                    };
                                    if let Some((dx, dy)) = delta {
                                        if preview.zoom.set_pan_clamped(
                                            (preview.zoom.pan.0 + dx, preview.zoom.pan.1 + dy),
                                            bounds,
                                            base_w,
                                            base_h,
                                        ) {
                                            cx.notify();
                                        }
                                        cx.stop_propagation();
                                    }
                                } else if preview.items.len() > 1 {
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
                                                        .accessibility_label("缩小")
                                                        .tooltip("缩小 (Ctrl+- / Ctrl+滚轮)")
                                                        .on_click(cx.listener(|s, _, _, cx| {
                                                            if let Some(preview) =
                                                                &mut s.image_preview
                                                            {
                                                                let bounds =
                                                                    preview.stage_bounds.get();
                                                                let (bw, bh) =
                                                                    preview.base_size.get();
                                                                if preview.zoom.zoom_at(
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
                                                        .accessibility_label("重置缩放")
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
                                                        .accessibility_label("放大")
                                                        .tooltip("放大 (Ctrl++ / Ctrl+滚轮)")
                                                        .on_click(cx.listener(|s, _, _, cx| {
                                                            if let Some(preview) =
                                                                &mut s.image_preview
                                                            {
                                                                let bounds =
                                                                    preview.stage_bounds.get();
                                                                let (bw, bh) =
                                                                    preview.base_size.get();
                                                                if preview.zoom.zoom_at(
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
                                                            .accessibility_label("上一张")
                                                            .tooltip("上一张（滚轮向上）")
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
                                                            .accessibility_label("下一张")
                                                            .tooltip("下一张（滚轮向下）")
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
                                        .child(
                                            Button::new("image-preview-close")
                                                .ghost()
                                                .icon(gpui::assets::IconName::X)
                                                .size(px(28.))
                                                .rounded(px(8.))
                                                .accessibility_label("关闭预览")
                                                .tooltip("关闭预览（Esc）")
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
                                                preview.zoom.zoom_at(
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
                                        if preview.zoom.scale > 1.0 {
                                            preview.pan_drag =
                                                Some((event.position, preview.zoom.pan));
                                            cx.notify();
                                        }
                                    }),
                                )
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
                                    if preview.zoom.set_pan_clamped(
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
                                        .rounded(px(10.))
                                        .object_fit(ObjectFit::Contain)
                                        .with_animation(
                                            ("image-preview-img-fade", preview.index),
                                            Animation::new(Duration::from_millis(130)),
                                            |el, t| {
                                                let ease = 1. - (1. - t).powi(3);
                                                el.opacity(0.35 + 0.65 * ease)
                                            },
                                        ),
                                ),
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
        ImageFormat, Path, Phase, Store, Url, Workspace, decode_base64, keep, payload, prepare,
        render_image,
    };
    use gpui::{ClipboardEntry, ExternalPaths, Focusable as _, component::input::Paste};
    use image::Rgba;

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
}
