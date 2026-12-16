use super::composer::{decode_base64, encode_base64};
use super::*;
use crate::attachment::{Attachments, FileAttachment, ImageAttachment};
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
}

pub(super) enum DraftKind {
    Image(ImageAttachment, Arc<RenderImage>),
    File(FileAttachment, Option<TempDir>),
}

pub(super) enum AttachmentSource {
    File(PathBuf),
    EncodedImage(Vec<u8>, ImageFormat),
    Bitmap(Vec<u8>),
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
        let task = task(&self.view)?;
        let chat = self.chats.tasks.get(&task.slug)?;
        (self.form.is_none()
            && !self.is_processing()
            && self.settings.can_use_provider(task.agent)
            && chat.phase.accepts_input())
        .then(|| (task.slug.clone(), chat.generation))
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

    pub(super) fn paste_chat_attachments(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((slug, generation)) = self.attachment_target() else {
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
                                        Click::OpenImagePreview(ImagePreview {
                                            items,
                                            index: active_index,
                                        }),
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
        let title_tip = current.title.clone();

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
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| {
                        s.click(Click::CloseImagePreview, w, cx);
                    }),
                )
                .child(
                    col()
                        .id("image-preview-card")
                        .role(Role::Dialog)
                        .aria_label(format!("大图预览 · {}", current.title))
                        .w(px(modal_w))
                        .h(px(modal_h))
                        .rounded(px(18.))
                        .bg(modal_bg)
                        .border_1()
                        .border_color(surfaces.edge)
                        .shadow(Surfaces::pane_shadow(cx))
                        .overflow_hidden()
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
                                                            .tooltip("上一张")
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
                                                            .tooltip("下一张")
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
                                .w(px(stage_w))
                                .h(px(stage_h))
                                .rounded_b(px(17.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(stage_bg)
                                .child(
                                    img(current.image.clone())
                                        .w(px(draw_w))
                                        .h(px(draw_h))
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
            workspace.chats.tasks.entry(slug.clone()).or_default().phase = Phase::Idle;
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
}
