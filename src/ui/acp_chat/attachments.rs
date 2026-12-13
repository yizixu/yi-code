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
    let format = ImageFormat::from_mime_type(&attachment.mime_type)?;
    let image = decode(Cursor::new(bytes), format).ok()?;
    Some(preview(&image))
}

fn prepare_image(name: String, image: DynamicImage) -> Result<DraftKind> {
    let image = if image.width() > MAX_IMAGE_EDGE || image.height() > MAX_IMAGE_EDGE {
        image.resize(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, FilterType::Triangle)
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
    let mut bgra = image.thumbnail(256, 256).into_rgba8();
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
        let name = match &draft.kind {
            DraftKind::Image(image, _) => &image.name,
            DraftKind::File(file, _) => &file.name,
        };
        let remove = Button::new(SharedString::from(format!("remove-attachment-{id}")))
            .ghost()
            .icon(Icon::new(gpui::assets::IconName::X).with_size(px(11.)))
            .size(px(20.))
            .rounded_md()
            .accessibility_label(format!("移除附件 · {name}"))
            .tooltip("移除附件")
            .on_click(cx.listener(move |s, _, _, cx| {
                if let Some(chat) = s.chats.tasks.get_mut(&slug) {
                    chat.draft_attachments
                        .retain(|attachment| attachment.id != id);
                    chat.attachment_error = None;
                    cx.notify();
                }
            }));
        let tile = div()
            .id(SharedString::from(format!("draft-attachment-{id}")))
            .role(Role::Group)
            .aria_label(name.clone())
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .flex_shrink_0();
        match &draft.kind {
            DraftKind::Image(image, preview) => {
                let tip = format!("{name}（{}×{}）", image.width, image.height);
                tile.relative()
                    .size(px(58.))
                    .overflow_hidden()
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(
                        img(preview.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .right(px(2.))
                            .rounded_md()
                            .bg(theme.background)
                            .child(remove),
                    )
                    .into_any_element()
            }
            DraftKind::File(..) => {
                let tip = name.clone();
                tile.flex()
                    .items_center()
                    .h(px(32.))
                    .max_w(px(216.))
                    .pl_2()
                    .pr_1()
                    .gap_1p5()
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(Icon::new(IconName::FileText).small().flex_shrink_0())
                    .child(div().min_w_0().truncate().text_sm().child(name.clone()))
                    .child(remove.flex_shrink_0())
                    .into_any_element()
            }
        }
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
