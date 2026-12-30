use super::*;
#[cfg(windows)]
use crate::file_preview::VideoPreview;
use crate::{
    attachment::ContextAttachment,
    file_preview::{
        self, Content, OfficePreview, PageTextLayer, PdfPreview, PresentationPreview,
        SpreadsheetPreview, TextSpan, WordPreview,
    },
};
use gpui::{
    assets::IconName as Asset,
    component::{
        clipboard::Clipboard,
        input::{Editor, EditorState, InputEvent, Position},
        menu::{ContextMenuExt, DropdownMenu},
        text::{TextView, TextViewState, TextViewStyle},
    },
};
use image::{ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use std::{
    cell::Cell,
    io::Cursor,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};
use url::Url;

const WHEEL_PIXEL_THRESHOLD: f32 = 40.0;
const WHEEL_PIXEL_COOLDOWN: Duration = Duration::from_millis(160);
const WHEEL_PIXEL_RESET_GAP: Duration = Duration::from_millis(320);
const FILE_WATCH_INTERVAL: Duration = Duration::from_secs(1);
const RECENT_LOAD_HASH_WINDOW: Duration = Duration::from_secs(2);

pub(super) const MIN_ZOOM: f32 = 0.25;
pub(super) const MAX_ZOOM: f32 = 5.0;
pub(super) const ZOOM_STEP_FACTOR: f32 = 1.2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ZoomPan {
    pub(super) scale: f32,
    pub(super) pan: (f32, f32),
}

impl Default for ZoomPan {
    fn default() -> Self {
        Self {
            scale: 1.0,
            pan: (0.0, 0.0),
        }
    }
}

impl ZoomPan {
    pub(super) fn reset(&mut self) {
        self.scale = 1.0;
        self.pan = (0.0, 0.0);
    }

    pub(super) fn percent(self) -> u32 {
        (self.scale * 100.0).round() as u32
    }

    pub(super) fn is_zoomed(self) -> bool {
        (self.scale - 1.0).abs() > 0.005 || self.pan.0.abs() > 0.5 || self.pan.1.abs() > 0.5
    }

    pub(super) fn can_zoom_in(self) -> bool {
        self.scale < MAX_ZOOM - 0.005
    }

    pub(super) fn can_zoom_out(self) -> bool {
        self.scale > MIN_ZOOM + 0.005
    }

    pub(super) fn clamp_pan(
        self,
        pan: (f32, f32),
        container_w: f32,
        container_h: f32,
        base_w: f32,
        base_h: f32,
    ) -> (f32, f32) {
        let max_x = ((base_w * self.scale - container_w) * 0.5).max(0.0);
        let max_y = ((base_h * self.scale - container_h) * 0.5).max(0.0);
        (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
    }

    pub(super) fn rect_for_base(
        self,
        container: Bounds<Pixels>,
        base_w: f32,
        base_h: f32,
    ) -> Option<Bounds<Pixels>> {
        let cw = f32::from(container.size.width);
        let ch = f32::from(container.size.height);
        if cw <= 0.0 || ch <= 0.0 || base_w <= 0.0 || base_h <= 0.0 {
            return None;
        }
        let w = base_w * self.scale;
        let h = base_h * self.scale;
        let (px_x, px_y) = self.clamp_pan(self.pan, cw, ch, base_w, base_h);
        let x = container.origin.x + px((cw - w) * 0.5 + px_x);
        let y = container.origin.y + px((ch - h) * 0.5 + px_y);
        Some(Bounds::new(point(x, y), size(px(w), px(h))))
    }

    pub(super) fn image_rect_for_fit(
        self,
        container: Bounds<Pixels>,
        img_w: f32,
        img_h: f32,
    ) -> Option<Bounds<Pixels>> {
        let fit = contained_image_rect(container, img_w, img_h)?;
        self.rect_for_base(
            container,
            f32::from(fit.size.width),
            f32::from(fit.size.height),
        )
    }

    pub(super) fn zoom_at(
        &mut self,
        factor: f32,
        cursor: Option<Point<Pixels>>,
        container: Bounds<Pixels>,
        base_w: f32,
        base_h: f32,
    ) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let old_scale = self.scale;
        let mut new_scale = (old_scale * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (new_scale - 1.0).abs() < 0.03 {
            new_scale = 1.0;
        }
        if (new_scale - old_scale).abs() < 1e-4 {
            return false;
        }
        let ratio = new_scale / old_scale;
        let cw = f32::from(container.size.width);
        let ch = f32::from(container.size.height);
        let next_pan = if let Some(pos) = cursor
            && cw > 0.0
            && ch > 0.0
        {
            let cx = f32::from(container.origin.x) + cw * 0.5;
            let cy = f32::from(container.origin.y) + ch * 0.5;
            let dx = f32::from(pos.x) - cx;
            let dy = f32::from(pos.y) - cy;
            (
                dx - (dx - self.pan.0) * ratio,
                dy - (dy - self.pan.1) * ratio,
            )
        } else {
            (self.pan.0 * ratio, self.pan.1 * ratio)
        };
        self.scale = new_scale;
        self.pan = if cw > 0.0 && ch > 0.0 && base_w > 0.0 && base_h > 0.0 {
            self.clamp_pan(next_pan, cw, ch, base_w, base_h)
        } else {
            (0.0, 0.0)
        };
        true
    }

    pub(super) fn set_pan_clamped(
        &mut self,
        pan: (f32, f32),
        container: Bounds<Pixels>,
        base_w: f32,
        base_h: f32,
    ) -> bool {
        let cw = f32::from(container.size.width);
        let ch = f32::from(container.size.height);
        if cw <= 0.0 || ch <= 0.0 || base_w <= 0.0 || base_h <= 0.0 {
            return false;
        }
        let clamped = self.clamp_pan(pan, cw, ch, base_w, base_h);
        if (clamped.0 - self.pan.0).abs() > 0.25 || (clamped.1 - self.pan.1).abs() > 0.25 {
            self.pan = clamped;
            true
        } else {
            false
        }
    }
}

pub(super) fn wheel_zoom_factor(delta: ScrollDelta) -> Option<f32> {
    match delta {
        ScrollDelta::Lines(lines) => {
            let value = if lines.y != 0.0 { lines.y } else { lines.x };
            if value > 0.0 {
                Some(ZOOM_STEP_FACTOR)
            } else if value < 0.0 {
                Some(1.0 / ZOOM_STEP_FACTOR)
            } else {
                None
            }
        }
        ScrollDelta::Pixels(pixels) => {
            let y = f32::from(pixels.y);
            if y.abs() < 0.01 {
                None
            } else {
                Some(1.004_f32.powf(y.clamp(-120.0, 120.0)))
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct WheelPager {
    pixel_accum: f32,
    last_pixel_event: Option<Instant>,
    last_pixel_turn: Option<Instant>,
}

impl WheelPager {
    pub(super) fn reset(&mut self) {
        self.pixel_accum = 0.0;
        self.last_pixel_event = None;
        self.last_pixel_turn = None;
    }

    pub(super) fn feed(
        &mut self,
        delta: ScrollDelta,
        touch_phase: TouchPhase,
        now: Instant,
    ) -> isize {
        match delta {
            ScrollDelta::Lines(lines) => {
                self.pixel_accum = 0.0;
                let value = if lines.y != 0.0 { lines.y } else { lines.x };
                if value < 0.0 {
                    1
                } else if value > 0.0 {
                    -1
                } else {
                    0
                }
            }
            ScrollDelta::Pixels(pixels) => {
                if touch_phase == TouchPhase::Ended {
                    self.pixel_accum = 0.0;
                    return 0;
                }
                let y = f32::from(pixels.y);
                let x = f32::from(pixels.x);
                let value = if y != 0.0 { y } else { x };
                if value == 0.0 {
                    return 0;
                }
                if self
                    .last_pixel_event
                    .is_some_and(|prev| now.saturating_duration_since(prev) > WHEEL_PIXEL_RESET_GAP)
                {
                    self.pixel_accum = 0.0;
                }
                self.last_pixel_event = Some(now);
                if self
                    .last_pixel_turn
                    .is_some_and(|prev| now.saturating_duration_since(prev) < WHEEL_PIXEL_COOLDOWN)
                {
                    return 0;
                }
                if self.pixel_accum != 0.0 && self.pixel_accum.signum() != value.signum() {
                    self.pixel_accum = 0.0;
                }
                self.pixel_accum += value;
                if self.pixel_accum.abs() >= WHEEL_PIXEL_THRESHOLD {
                    let step = if self.pixel_accum < 0.0 { 1 } else { -1 };
                    self.pixel_accum = 0.0;
                    self.last_pixel_turn = Some(now);
                    step
                } else {
                    0
                }
            }
        }
    }
}

fn step_index(current: usize, count: usize, delta: isize) -> Option<usize> {
    if count <= 1 || delta == 0 {
        return None;
    }
    let next = current.checked_add_signed(delta)?;
    (next < count).then_some(next)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TextPos {
    span: usize,
    char_idx: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageTextSelection {
    anchor: TextPos,
    focus: TextPos,
}

impl PageTextSelection {
    fn ordered(self) -> (TextPos, TextPos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    fn is_empty(self) -> bool {
        self.anchor == self.focus
    }
}

pub(super) struct FilePreview {
    pub(super) path: Arc<Path>,
    content: Option<Result<Content, String>>,
    editor: Option<Entity<EditorState>>,
    editor_sub: Option<Subscription>,
    saved_text: String,
    dirty: bool,
    saving: bool,
    save_task: Option<Task<()>>,
    save_error: Option<String>,
    markdown: Option<Entity<TextViewState>>,
    office_markdown: Option<Entity<TextViewState>>,
    office_markdown_sub: Option<Subscription>,
    show_markdown_source: bool,
    show_office_text: bool,
    line: Option<u32>,
    task: Option<Task<()>>,
    loading: bool,
    loaded_sig: Option<file_preview::FileSignature>,
    loaded_at: Option<Instant>,
    externally_modified: bool,
    checking: bool,
    check_task: Option<Task<()>>,
    watch_active: bool,
    watch_task: Option<Task<()>>,
    wheel_pager: WheelPager,
    #[cfg(windows)]
    video_frame: Option<Arc<RenderImage>>,
    #[cfg(windows)]
    video_task: Option<Task<()>>,
    #[cfg(windows)]
    seek_bounds: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    page_bounds: Rc<Cell<Bounds<Pixels>>>,
    text_selection: Option<PageTextSelection>,
    office_text_quote: Option<String>,
    selecting_text: bool,
    annotation_open: bool,
    annotation_needs_focus: bool,
    annotation_submitting: bool,
    annotation_input: Option<Entity<TextareaState>>,
    annotation_input_sub: Option<Subscription>,
    annotation_task: Option<Task<()>>,
    zoom: ZoomPan,
    pan_drag: Option<(MouseButton, Point<Pixels>, (f32, f32))>,
}

pub(super) struct OpenPreview(pub PathBuf);

impl EventEmitter<OpenPreview> for FilePreview {}

pub(super) struct OpenImagePreview(pub acp_chat::ImagePreview);

impl EventEmitter<OpenImagePreview> for FilePreview {}

pub(super) struct AnnotateSelection {
    pub(super) context: ContextAttachment,
    pub(super) comment: String,
    pub(super) screenshot_png: Option<Vec<u8>>,
}

impl EventEmitter<AnnotateSelection> for FilePreview {}

impl FilePreview {
    pub(super) fn new(path: Arc<Path>, line: Option<u32>, cx: &mut Context<Self>) -> Self {
        let mut preview = Self {
            path,
            content: None,
            editor: None,
            editor_sub: None,
            saved_text: String::new(),
            dirty: false,
            saving: false,
            save_task: None,
            save_error: None,
            markdown: None,
            office_markdown: None,
            office_markdown_sub: None,
            show_markdown_source: line.is_some(),
            show_office_text: false,
            line,
            task: None,
            loading: false,
            loaded_sig: None,
            loaded_at: None,
            externally_modified: false,
            checking: false,
            check_task: None,
            watch_active: false,
            watch_task: None,
            wheel_pager: WheelPager::default(),
            #[cfg(windows)]
            video_frame: None,
            #[cfg(windows)]
            video_task: None,
            #[cfg(windows)]
            seek_bounds: Rc::new(Cell::new(Bounds::default())),
            focus: cx.focus_handle(),
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            page_bounds: Rc::new(Cell::new(Bounds::default())),
            text_selection: None,
            office_text_quote: None,
            selecting_text: false,
            annotation_open: false,
            annotation_needs_focus: false,
            annotation_submitting: false,
            annotation_input: None,
            annotation_input_sub: None,
            annotation_task: None,
            zoom: ZoomPan::default(),
            pan_drag: None,
        };
        preview.refresh(cx);
        preview
    }

    pub(super) fn reveal_line(&mut self, line: u32, cx: &mut Context<Self>) {
        self.line = Some(line);
        if self.is_markdown() {
            self.show_markdown_source = true;
        }
        cx.notify();
    }

    fn is_markdown(&self) -> bool {
        self.path.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        })
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }

    #[cfg(test)]
    pub(super) fn loaded_text(&self) -> Option<&str> {
        match &self.content {
            Some(Ok(Content::Text { text, .. })) => Some(text.as_str()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn is_externally_modified(&self) -> bool {
        self.externally_modified
    }

    #[cfg(test)]
    pub(super) fn set_dirty_for_test(&mut self, dirty: bool) {
        self.dirty = dirty;
    }

    pub(super) fn can_edit_text(&self) -> bool {
        matches!(
            self.content,
            Some(Ok(Content::Text {
                truncated: false,
                ..
            }))
        )
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving || !self.dirty {
            return;
        }
        let Some(Ok(Content::Text {
            truncated: false,
            format,
            ..
        })) = self.content
        else {
            return;
        };
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let text = editor.read(cx).value().to_string();
        let path = self.path.clone();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| t("file", "文件").into());
        self.saving = true;
        self.save_error = None;
        self.check_task = None;
        self.checking = false;
        let saved_snapshot = text.clone();
        let write = cx
            .background_executor()
            .spawn(async move { file_preview::write_text_with_signature(&path, &text, format) });
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |view, cx| {
                view.saving = false;
                match result {
                    Ok(sig) => {
                        view.loaded_sig = sig;
                        view.loaded_at = Some(Instant::now());
                        view.externally_modified = false;
                        view.saved_text = saved_snapshot.clone();
                        view.save_error = None;
                        if let Some(Ok(Content::Text { text, .. })) = &mut view.content {
                            *text = saved_snapshot.clone();
                        }
                        view.dirty = view
                            .editor
                            .as_ref()
                            .is_some_and(|e| e.read(cx).value().as_ref() != view.saved_text);
                        super::notices::push_global_notice(
                            super::notices::NoticeLevel::Success,
                            tf!("Saved {file_name}", "已保存 {file_name}"),
                            cx,
                        );
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        view.save_error = Some(msg.clone());
                        super::notices::push_global_notice(
                            super::notices::NoticeLevel::Error,
                            tf!(
                                "Failed to save {file_name}: {msg}",
                                "保存 {file_name} 失败：{msg}"
                            ),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn revert(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.dirty = false;
        self.externally_modified = false;
        self.save_error = None;
        self.refresh(cx);
    }

    pub(super) fn save_buttons(preview: &Entity<Self>, cx: &App) -> Vec<Button> {
        let view = preview.read(cx);
        if !view.can_edit_text() || (!view.dirty && !view.saving) {
            return Vec::new();
        }
        let saving = view.saving;
        let revert_preview = preview.clone();
        let save_preview = preview.clone();
        vec![
            Button::new("preview-revert")
                .ghost()
                .xsmall()
                .size(px(24.))
                .flex_shrink_0()
                .rounded(px(6.))
                .icon(Asset::RotateCcw)
                .disabled(saving)
                .tooltip(t("Discard changes and reload", "放弃修改并重新加载"))
                .accessibility_label(t("Discard changes and reload", "放弃修改并重新加载"))
                .on_click(move |_, _, cx| {
                    revert_preview.update(cx, |view, cx| view.revert(cx));
                }),
            Button::new("preview-save")
                .primary()
                .xsmall()
                .h(px(24.))
                .px_2()
                .flex_shrink_0()
                .rounded(px(6.))
                .disabled(saving)
                .label(if saving {
                    t("Saving...", "保存中…")
                } else {
                    t("Save", "保存")
                })
                .tooltip(t("Save file (Ctrl+S)", "保存文件 (Ctrl+S)"))
                .accessibility_label(t("Save file", "保存文件"))
                .on_click(move |_, _, cx| {
                    save_preview.update(cx, |view, cx| view.save(cx));
                }),
        ]
    }

    pub(super) fn view_mode_button(preview: &Entity<Self>, cx: &App) -> Option<Button> {
        let view = preview.read(cx);
        if view.is_markdown() {
            let (label, tooltip) = if view.show_markdown_source {
                (
                    t("Preview", "预览"),
                    t("Show Markdown preview", "显示 Markdown 预览"),
                )
            } else {
                (
                    t("Source", "源码"),
                    t("Edit Markdown source", "编辑 Markdown 源码"),
                )
            };
            let preview = preview.clone();
            return Some(
                Button::new("markdown-mode")
                    .ghost()
                    .small()
                    .label(label)
                    .tooltip(tooltip)
                    .accessibility_label(tooltip)
                    .on_click(move |_, _, cx| {
                        preview.update(cx, |view, cx| {
                            view.show_markdown_source = !view.show_markdown_source;
                            if !view.show_markdown_source {
                                view.markdown = None;
                            }
                            cx.notify();
                        });
                    }),
            );
        }
        if matches!(view.content, Some(Ok(Content::Office(_)))) {
            let (label, tooltip) = if view.show_office_text {
                (
                    t("Layout", "排版"),
                    t(
                        "Switch back to original layout preview",
                        "切换回原版排版预览",
                    ),
                )
            } else {
                (
                    t("Text", "文本"),
                    t(
                        "Switch to selectable text view",
                        "切换到可自由选择的文本视图",
                    ),
                )
            };
            let preview = preview.clone();
            return Some(
                Button::new("office-view-mode")
                    .ghost()
                    .small()
                    .label(label)
                    .tooltip(tooltip)
                    .accessibility_label(tooltip)
                    .on_click(move |_, _, cx| {
                        preview.update(cx, |view, cx| {
                            view.show_office_text = !view.show_office_text;
                            view.reset_annotation_state();
                            cx.notify();
                        });
                    }),
            );
        }
        if browser_pane::is_html_preview_file(&view.path) {
            let path = view.path.clone();
            return Some(
                Button::new("html-browser-preview")
                    .ghost()
                    .small()
                    .icon(Asset::Globe)
                    .label(t("Browser Preview", "浏览器预览"))
                    .tooltip(t(
                        "Preview this HTML file in the sidebar browser",
                        "在右侧栏浏览器中预览此 HTML 文件",
                    ))
                    .accessibility_label(t("Preview in sidebar browser", "在右侧栏浏览器中预览"))
                    .on_click(move |_, window, cx| {
                        browser_pane::open_file_in_global_browser(&path, window, cx);
                    }),
            );
        }
        None
    }

    fn markdown(&self, state: &Entity<TextViewState>, cx: &Context<Self>) -> impl IntoElement {
        let base_url = Url::from_file_path(dunce::simplified(&self.path)).ok();
        let image_dir = self.path.parent().map(Path::to_path_buf);
        let preview = cx.weak_entity();
        let image_preview_target = preview.clone();
        let on_image_preview: super::markdown_image::PreviewCallback =
            Arc::new(move |modal, _, cx| {
                let _ = image_preview_target.update(cx, |_, cx| {
                    cx.emit(OpenImagePreview(modal));
                });
            });
        div()
            .id("markdown-preview")
            .role(Role::Document)
            .aria_label(t("Markdown preview", "Markdown 预览"))
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px(px(SIDE_PANEL_INSET))
            .child(super::appearance::markdown_accent(
                super::markdown_image::attach_text_view(
                    TextView::new(state)
                        .markdown_extensions(super::math::extensions())
                        .min_w_0()
                        .overflow_hidden()
                        .py_3()
                        .scrollable(true)
                        .selectable(true)
                        .style(
                            TextViewStyle::default()
                                .table(StyleRefinement::default().bg(cx.theme().secondary))
                                .table_head(super::appearance::markdown_table_head_style(cx)),
                        )
                        .code_block_actions(|block, _, _| {
                            Clipboard::new("copy-markdown-code")
                                .value(block.code())
                                .small()
                                .tooltip(t("Copy code", "复制代码"))
                                .accessibility_label(t("Copy code", "复制代码"))
                        })
                        .on_link_click(move |target, _, _, cx| {
                            let Ok(url) = Url::options().base_url(base_url.as_ref()).parse(target)
                            else {
                                return;
                            };
                            match url.scheme() {
                                "http" | "https" => cx.open_url(url.as_str()),
                                "file" if !target.starts_with('#') => {
                                    if let Ok(path) = url.to_file_path() {
                                        let _ =
                                            preview.update(cx, |_, cx| cx.emit(OpenPreview(path)));
                                    }
                                }
                                _ => {}
                            }
                        }),
                    image_dir,
                    Some(on_image_preview),
                ),
                cx,
            ))
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.reload_from_disk(true, cx);
    }

    fn reload_from_disk(&mut self, reset_zoom: bool, cx: &mut Context<Self>) {
        self.check_task = None;
        self.checking = false;
        self.externally_modified = false;
        self.wheel_pager.reset();
        if reset_zoom {
            self.zoom.reset();
        }
        self.pan_drag = None;
        #[cfg(windows)]
        self.stop_video_loop(cx);
        let path = self.path.clone();
        self.loading = true;
        let task = cx
            .background_executor()
            .spawn(async move { file_preview::read_with_signature(&path) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let (sig, result) = task.await;
            let content = result.map_err(|err| format!("{err:#}"));
            let _ = this.update(cx, |view, cx| {
                view.apply_loaded_content(Some(sig), content, true, cx);
            });
        }));
        cx.notify();
    }

    pub(super) fn set_watch_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.watch_active == active {
            return;
        }
        self.watch_active = active;
        if !active {
            self.watch_task = None;
            return;
        }
        self.watch_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(FILE_WATCH_INTERVAL).await;
                let keep_going = this.update(cx, |view, cx| {
                    if !view.watch_active {
                        return false;
                    }
                    view.check_for_changes(false, cx);
                    true
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn check_for_changes(&mut self, force_hash: bool, cx: &mut Context<Self>) {
        if self.loading || self.saving || self.checking || self.content.is_none() {
            return;
        }
        if self.dirty && self.externally_modified {
            return;
        }
        let verify_hash = force_hash
            || self
                .loaded_at
                .is_some_and(|at| at.elapsed() < RECENT_LOAD_HASH_WINDOW);
        let path = self.path.clone();
        let loaded_sig = self.loaded_sig;
        self.checking = true;
        let check = cx
            .background_executor()
            .spawn(async move { file_preview::file_changed_since(loaded_sig, &path, verify_hash) });
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let changed = check.await;
            let _ = this.update(cx, |view, cx| {
                view.checking = false;
                view.check_task = None;
                if view.loading || view.saving {
                    return;
                }
                if !changed {
                    if view.line.is_some() {
                        cx.notify();
                    }
                    return;
                }
                if view.dirty {
                    if !view.externally_modified {
                        view.externally_modified = true;
                        cx.notify();
                    }
                } else {
                    view.reload_from_disk(false, cx);
                }
            });
        }));
    }

    pub(super) fn pause_media(&mut self, _cx: &mut Context<Self>) {
        #[cfg(windows)]
        if let Some(Ok(Content::Video(video))) = &self.content {
            video.pause();
            _cx.notify();
        }
    }

    #[cfg(windows)]
    fn stop_video_loop(&mut self, cx: &mut Context<Self>) {
        self.video_task = None;
        if let Some(old) = self.video_frame.take() {
            cx.drop_image(old, None);
        }
    }

    #[cfg(windows)]
    fn start_video_loop(&mut self, video: &VideoPreview, cx: &mut Context<Self>) {
        #[cfg(windows)]
        self.stop_video_loop(cx);
        if let Some(frame) = video.take_frame() {
            self.video_frame = Some(frame);
        }
        let rx = video.wake_rx();
        let video = video.clone();
        self.video_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let playing = video.snapshot().playing;
                if playing {
                    let recv = rx.recv();
                    let tick = cx.background_executor().timer(Duration::from_millis(200));
                    futures_util::pin_mut!(recv, tick);
                    if let futures_util::future::Either::Left((Err(_), _)) =
                        futures_util::future::select(recv, tick).await
                    {
                        break;
                    }
                } else if rx.recv().await.is_err() {
                    break;
                }
                let next_frame = video.take_frame();
                let updated = this.update(cx, |view, cx| {
                    if let Some(frame) = next_frame
                        && let Some(old) = view.video_frame.replace(frame)
                    {
                        cx.drop_image(old, None);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
    }

    fn step_page(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        if self.loading || delta == 0 {
            return false;
        }
        let Some(Ok(content)) = &self.content else {
            return false;
        };
        match content {
            Content::Pdf(pdf) => {
                let Some(next) = step_index(pdf.index as usize, pdf.count as usize, delta) else {
                    return false;
                };
                let pdf = pdf.clone();
                self.load(move || pdf.page(next as u32).map(Content::Pdf), cx);
                true
            }
            Content::Office(OfficePreview::Word(word)) => {
                let Some(next) =
                    step_index(word.pdf.index as usize, word.pdf.count as usize, delta)
                else {
                    return false;
                };
                let word = word.clone();
                self.load(
                    move || {
                        word.page(next as u32)
                            .map(|w| Content::Office(OfficePreview::Word(w)))
                    },
                    cx,
                );
                true
            }
            Content::Office(OfficePreview::Presentation(deck)) => {
                let Some(next) = step_index(deck.index, deck.count, delta) else {
                    return false;
                };
                let deck = deck.clone();
                self.load(
                    move || {
                        deck.slide(next)
                            .map(|d| Content::Office(OfficePreview::Presentation(d)))
                    },
                    cx,
                );
                true
            }
            Content::Office(OfficePreview::Spreadsheet(sheet)) => {
                let Some(next) = step_index(sheet.active, sheet.sheets.len(), delta) else {
                    return false;
                };
                let sheet = sheet.clone();
                self.load(
                    move || {
                        sheet
                            .select_sheet(next)
                            .map(|s| Content::Office(OfficePreview::Spreadsheet(s)))
                    },
                    cx,
                );
                true
            }
            _ => false,
        }
    }

    fn current_image_dimensions(&self) -> Option<(f32, f32)> {
        let image = match &self.content {
            Some(Ok(Content::Image(image))) => image,
            Some(Ok(Content::Pdf(pdf))) => &pdf.image,
            Some(Ok(Content::Office(OfficePreview::Word(word)))) => &word.pdf.image,
            Some(Ok(Content::Office(OfficePreview::Presentation(deck)))) => &deck.image,
            Some(Ok(Content::Office(OfficePreview::Spreadsheet(sheet)))) => sheet.image.as_ref()?,
            _ => return None,
        };
        let sz = image.size(0);
        let w = sz.width.0 as f32;
        let h = sz.height.0 as f32;
        (w > 0.0 && h > 0.0).then_some((w, h))
    }

    fn zoom_base_size(&self, container: Bounds<Pixels>) -> (f32, f32) {
        let Some((img_w, img_h)) = self.current_image_dimensions() else {
            return (0.0, 0.0);
        };
        contained_image_rect(container, img_w, img_h)
            .map(|r| (f32::from(r.size.width), f32::from(r.size.height)))
            .unwrap_or((0.0, 0.0))
    }

    fn apply_zoom(
        &mut self,
        factor: f32,
        cursor: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let container = self.viewport_bounds.get();
        let (base_w, base_h) = self.zoom_base_size(container);
        if self.zoom.zoom_at(factor, cursor, container, base_w, base_h) {
            cx.notify();
            true
        } else {
            false
        }
    }

    fn reset_zoom(&mut self, cx: &mut Context<Self>) -> bool {
        if self.zoom.is_zoomed() || self.pan_drag.is_some() {
            self.zoom.reset();
            self.pan_drag = None;
            cx.notify();
            true
        } else {
            false
        }
    }

    fn pan_by(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) -> bool {
        if self.zoom.scale <= 1.0 {
            return false;
        }
        let container = self.viewport_bounds.get();
        let (base_w, base_h) = self.zoom_base_size(container);
        if self.zoom.set_pan_clamped(
            (self.zoom.pan.0 + dx, self.zoom.pan.1 + dy),
            container,
            base_w,
            base_h,
        ) {
            cx.notify();
            true
        } else {
            false
        }
    }

    fn handle_preview_wheel(
        &mut self,
        event: &ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary = event.modifiers.control || event.modifiers.platform;
        if primary {
            cx.stop_propagation();
            if let Some(factor) = wheel_zoom_factor(event.delta) {
                self.apply_zoom(factor, Some(event.position), cx);
            }
            return;
        }
        if matches!(self.content, Some(Ok(Content::Image(_)))) {
            if self.zoom.scale > 1.0 {
                cx.stop_propagation();
                let (dx, dy) = match event.delta {
                    ScrollDelta::Lines(lines) => (lines.x * 40.0, lines.y * 40.0),
                    ScrollDelta::Pixels(pixels) => (f32::from(pixels.x), f32::from(pixels.y)),
                };
                if event.modifiers.shift {
                    self.pan_by(if dy != 0.0 { dy } else { dx }, 0.0, cx);
                } else {
                    self.pan_by(dx, dy, cx);
                }
            }
            return;
        }
        cx.stop_propagation();
        if self.loading {
            return;
        }
        let step = self
            .wheel_pager
            .feed(event.delta, event.touch_phase, Instant::now());
        if step != 0 {
            self.step_page(step, cx);
        }
    }

    fn load(
        &mut self,
        read: impl FnOnce() -> anyhow::Result<Content> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.loading = true;
        let task = cx.background_executor().spawn(async move { read() });
        self.task = Some(cx.spawn(async move |this, cx| {
            let content = task.await.map_err(|err| format!("{err:#}"));
            let _ = this.update(cx, |view, cx| {
                view.apply_loaded_content(None, content, false, cx);
            });
        }));
        cx.notify();
    }

    fn apply_loaded_content(
        &mut self,
        disk_sig: Option<Option<file_preview::FileSignature>>,
        content: Result<Content, String>,
        from_disk: bool,
        cx: &mut Context<Self>,
    ) {
        #[cfg(windows)]
        let video = match &content {
            Ok(Content::Video(video)) => Some(video.clone()),
            _ => None,
        };
        let previous = self.content.replace(content);
        if from_disk && let Some(Ok(old)) = previous {
            drop_content_images(old, cx);
        }
        if let Some(sig) = disk_sig {
            self.loaded_sig = sig;
            self.loaded_at = Some(Instant::now());
            self.externally_modified = false;
        }
        self.loading = false;
        self.editor = None;
        self.editor_sub = None;
        self.saved_text.clear();
        self.dirty = false;
        self.saving = false;
        self.save_task = None;
        self.save_error = None;
        self.markdown = None;
        self.office_markdown = None;
        self.office_markdown_sub = None;
        self.reset_annotation_state();
        self.zoom.pan = (0.0, 0.0);
        self.pan_drag = None;
        self.page_bounds.set(Bounds::default());
        #[cfg(windows)]
        if let Some(video) = video {
            self.start_video_loop(&video, cx);
        } else {
            #[cfg(windows)]
            self.stop_video_loop(cx);
        }
        cx.notify();
    }

    fn reset_annotation_state(&mut self) {
        self.text_selection = None;
        self.office_text_quote = None;
        self.selecting_text = false;
        self.annotation_open = false;
        self.annotation_needs_focus = false;
        self.annotation_submitting = false;
        self.annotation_task = None;
    }

    pub(super) fn finish_annotation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_annotation_state();
        if let Some(input) = &self.annotation_input {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        if let Some(md) = &self.office_markdown {
            md.update(cx, |state, cx| state.clear_selection(cx));
        }
        cx.notify();
    }

    fn dismiss_office_annotation(
        &mut self,
        clear_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.annotation_open = false;
        self.annotation_needs_focus = false;
        self.annotation_submitting = false;
        self.annotation_task = None;
        if clear_selection {
            self.text_selection = None;
            self.office_text_quote = None;
            self.selecting_text = false;
            if let Some(input) = &self.annotation_input {
                input.update(cx, |i, cx| i.set_value("", window, cx));
            }
            if let Some(md) = &self.office_markdown {
                md.update(cx, |state, cx| state.clear_selection(cx));
            }
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn open_office_annotation(
        &mut self,
        reset_comment: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.current_annotation_selected_text().is_none() {
            return;
        }
        self.annotation_open = true;
        self.annotation_needs_focus = true;
        self.annotation_submitting = false;
        self.annotation_task = None;
        if reset_comment && let Some(input) = &self.annotation_input {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        cx.notify();
    }

    fn ensure_annotation_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some(input) = &self.annotation_input {
            return input.clone();
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .submit_on_enter(true)
                .placeholder(t(
                    "Describe edits or add an annotation note...",
                    "描述修改意见或标注说明…",
                ))
        });
        let sub =
            cx.subscribe_in(
                &input,
                window,
                |view, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { shift: false, .. } => {
                        view.submit_office_annotation(window, cx);
                    }
                    InputEvent::Change => {
                        cx.notify();
                    }
                    _ => {}
                },
            );
        self.annotation_input = Some(input.clone());
        self.annotation_input_sub = Some(sub);
        input
    }

    fn current_office_text_layer(&self) -> Option<&Arc<PageTextLayer>> {
        match &self.content {
            Some(Ok(Content::Office(office))) => office.text_layer(),
            _ => None,
        }
    }

    fn current_office_image(&self) -> Option<Arc<RenderImage>> {
        match &self.content {
            Some(Ok(Content::Office(OfficePreview::Word(word)))) => Some(word.pdf.image.clone()),
            Some(Ok(Content::Office(OfficePreview::Presentation(deck)))) => {
                Some(deck.image.clone())
            }
            Some(Ok(Content::Office(OfficePreview::Spreadsheet(sheet)))) => sheet.image.clone(),
            _ => None,
        }
    }

    fn current_office_selection_rects(&self) -> Vec<(f32, f32, f32, f32)> {
        let Some(sel) = self.text_selection.filter(|sel| !sel.is_empty()) else {
            return Vec::new();
        };
        self.current_office_text_layer()
            .map(|layer| selection_rects(layer, sel))
            .unwrap_or_default()
    }

    fn selected_office_text(&self) -> Option<String> {
        let sel = self.text_selection?;
        if sel.is_empty() {
            return None;
        }
        let layer = self.current_office_text_layer()?;
        let text = extract_selected_text(layer, sel);
        (!text.is_empty()).then_some(text)
    }

    fn current_annotation_selected_text(&self) -> Option<String> {
        if self.show_office_text {
            self.office_text_quote
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        } else {
            self.selected_office_text()
        }
    }

    fn office_location_info(&self) -> Option<OfficeAnnotationLocation> {
        let Some(Ok(Content::Office(office))) = &self.content else {
            return None;
        };
        let file_name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| t("Document", "文档").to_owned());
        if self.show_office_text {
            let kind = match office {
                OfficePreview::Word(_) => "Word",
                OfficePreview::Spreadsheet(_) => "Excel",
                OfficePreview::Presentation(_) => "PPT",
            };
            return Some(OfficeAnnotationLocation {
                badge: tf!("{kind} · Text View", "{kind} · 文本视图"),
                location: t("Text View", "文本视图").to_owned(),
                summary: tf!("{file_name} · Text View", "{file_name} · 文本视图"),
            });
        }
        match office {
            OfficePreview::Word(word) => Some(OfficeAnnotationLocation {
                badge: tf!("Word · Page {}", "Word · 第 {} 页", word.pdf.index + 1),
                location: tf!(
                    "Page {} of {}",
                    "第 {} 页 / 共 {} 页",
                    word.pdf.index + 1,
                    word.pdf.count
                ),
                summary: tf!(
                    "{file_name} · Page {}",
                    "{file_name} · 第 {} 页",
                    word.pdf.index + 1
                ),
            }),
            OfficePreview::Spreadsheet(sheet) => {
                let sheet_name = sheet
                    .sheets
                    .get(sheet.active)
                    .map(|s| s.name.as_str())
                    .unwrap_or_else(|| t("Sheet", "工作表"));
                let location = if sheet.sheets.len() > 1 {
                    tf!(
                        "Sheet \"{sheet_name}\" ({}/{})",
                        "工作表「{sheet_name}」（第 {}/{} 个）",
                        sheet.active + 1,
                        sheet.sheets.len()
                    )
                } else {
                    tf!("Sheet \"{sheet_name}\"", "工作表「{sheet_name}」")
                };
                Some(OfficeAnnotationLocation {
                    badge: format!("Excel · {sheet_name}"),
                    location,
                    summary: format!("{file_name} · {sheet_name}"),
                })
            }
            OfficePreview::Presentation(deck) => Some(OfficeAnnotationLocation {
                badge: tf!("PPT · Slide {}", "PPT · 第 {} 张", deck.index + 1),
                location: tf!(
                    "Slide {} of {}",
                    "第 {} 张幻灯片 / 共 {} 张",
                    deck.index + 1,
                    deck.count
                ),
                summary: tf!(
                    "{file_name} · Slide {}",
                    "{file_name} · 第 {} 张",
                    deck.index + 1
                ),
            }),
        }
    }

    fn copy_selected_office_text(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.current_annotation_selected_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        super::notices::push_global_notice(
            super::notices::NoticeLevel::Success,
            t("Selected text copied", "已复制选中文本"),
            cx,
        );
        true
    }

    fn submit_office_annotation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.annotation_submitting {
            return;
        }
        let Some(selected_text) = self.current_annotation_selected_text() else {
            return;
        };
        let Some(loc) = self.office_location_info() else {
            return;
        };
        let comment = self
            .annotation_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let context = build_office_annotation_context(&self.path, &loc, &selected_text);

        if !self.show_office_text
            && let Some(image) = self.current_office_image()
        {
            let rects = self.current_office_selection_rects();
            if !rects.is_empty() {
                let highlight_rgba = hsla_to_rgba_u8(cx.theme().ring, 0.28);
                self.annotation_submitting = true;
                cx.notify();
                let crop_task = cx.background_executor().spawn(async move {
                    crop_office_selection_png(&image, &rects, highlight_rgba)
                });
                self.annotation_task = Some(cx.spawn_in(window, async move |this, cx| {
                    let screenshot_png = crop_task.await;
                    let _ = this.update(cx, |view, cx| {
                        view.annotation_submitting = false;
                        view.annotation_task = None;
                        cx.emit(AnnotateSelection {
                            context,
                            comment,
                            screenshot_png,
                        });
                        cx.notify();
                    });
                }));
                return;
            }
        }

        cx.emit(AnnotateSelection {
            context,
            comment,
            screenshot_png: None,
        });
    }

    fn capture_office_text_view_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.office_markdown.clone() else {
            return;
        };
        let weak = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let selected = state.read(cx).selected_text();
            let trimmed = selected.trim().to_owned();
            if trimmed.is_empty() {
                return;
            }
            let _ = weak.update(cx, |view, cx| {
                if !view.show_office_text {
                    return;
                }
                let changed = view.office_text_quote.as_deref() != Some(trimmed.as_str());
                view.office_text_quote = Some(trimmed);
                view.open_office_annotation(changed, window, cx);
            });
        });
    }

    fn select_all_office_text(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(layer) = self.current_office_text_layer() else {
            return false;
        };
        let Some(last) = layer.spans.last() else {
            return false;
        };
        let last_idx = layer.spans.len() - 1;
        let last_chars = last.text.chars().count();
        self.text_selection = Some(PageTextSelection {
            anchor: TextPos {
                span: 0,
                char_idx: 0,
            },
            focus: TextPos {
                span: last_idx,
                char_idx: last_chars,
            },
        });
        cx.notify();
        true
    }

    fn handle_zoom_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let k = &event.keystroke;
        let primary = k.modifiers.control || k.modifiers.platform;
        if primary && (k.key == "=" || k.key == "+") {
            self.apply_zoom(ZOOM_STEP_FACTOR, None, cx);
            cx.stop_propagation();
            return true;
        }
        if primary && k.key == "-" {
            self.apply_zoom(1.0 / ZOOM_STEP_FACTOR, None, cx);
            cx.stop_propagation();
            return true;
        }
        if primary && k.key == "0" {
            self.reset_zoom(cx);
            cx.stop_propagation();
            return true;
        }
        if !primary && !k.modifiers.alt && self.zoom.scale > 1.0 {
            let step = 64.0;
            let pan = match k.key.as_str() {
                "up" => Some((0.0, step)),
                "down" => Some((0.0, -step)),
                "left" => Some((step, 0.0)),
                "right" => Some((-step, 0.0)),
                _ => None,
            };
            if let Some((dx, dy)) = pan {
                self.pan_by(dx, dy, cx);
                cx.stop_propagation();
                return true;
            }
        }
        false
    }

    fn handle_image_key_down(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handle_zoom_key_down(event, cx) {
            return;
        }
        if event.keystroke.key == "escape" && self.reset_zoom(cx) {
            cx.stop_propagation();
        }
    }

    fn handle_office_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handle_zoom_key_down(event, cx) {
            return;
        }
        let k = &event.keystroke;
        let primary = k.modifiers.control || k.modifiers.platform;
        if primary && k.key.eq_ignore_ascii_case("c") {
            if self.copy_selected_office_text(cx) {
                cx.stop_propagation();
            }
        } else if primary && k.key.eq_ignore_ascii_case("a") {
            if self.select_all_office_text(cx) {
                self.open_office_annotation(true, window, cx);
                cx.stop_propagation();
            }
        } else if k.key == "escape" {
            if self.annotation_open || self.text_selection.is_some() {
                self.dismiss_office_annotation(true, window, cx);
                cx.stop_propagation();
            } else if self.reset_zoom(cx) {
                cx.stop_propagation();
            }
        }
    }

    fn zoom_controls(&self, selectable: bool, cx: &Context<Self>) -> Div {
        let reset_tip = if selectable {
            t(
                "Reset zoom (Ctrl+0) · Hold right/middle button or Alt+left drag to pan when zoomed",
                "重置缩放 (Ctrl+0) · 放大后按住右键/中键或 Alt+左键拖动",
            )
        } else {
            t(
                "Reset zoom (Ctrl+0) · Drag to pan when zoomed, double-click to toggle zoom",
                "重置缩放 (Ctrl+0) · 放大后可拖拽平移，双击快速缩放",
            )
        };
        row()
            .flex_shrink_0()
            .items_center()
            .gap_0p5()
            .child(
                Button::new("preview-zoom-out")
                    .ghost()
                    .xsmall()
                    .size(px(24.))
                    .rounded(px(6.))
                    .icon(Asset::Minus)
                    .tooltip(t(
                        "Zoom out (Ctrl+- / Ctrl+Scroll)",
                        "缩小 (Ctrl+- / Ctrl+滚轮)",
                    ))
                    .accessibility_label(t("Zoom out", "缩小"))
                    .disabled(!self.zoom.can_zoom_out())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.apply_zoom(1.0 / ZOOM_STEP_FACTOR, None, cx);
                    })),
            )
            .child(
                Button::new("preview-zoom-reset")
                    .ghost()
                    .xsmall()
                    .h(px(24.))
                    .px_1p5()
                    .rounded(px(6.))
                    .label(format!("{}%", self.zoom.percent()))
                    .tooltip(reset_tip)
                    .accessibility_label(t("Reset zoom", "重置缩放"))
                    .disabled(!self.zoom.is_zoomed())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.reset_zoom(cx);
                    })),
            )
            .child(
                Button::new("preview-zoom-in")
                    .ghost()
                    .xsmall()
                    .size(px(24.))
                    .rounded(px(6.))
                    .icon(Asset::Plus)
                    .tooltip(t(
                        "Zoom in (Ctrl++ / Ctrl+Scroll)",
                        "放大 (Ctrl++ / Ctrl+滚轮)",
                    ))
                    .accessibility_label(t("Zoom in", "放大"))
                    .disabled(!self.zoom.can_zoom_in())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.apply_zoom(ZOOM_STEP_FACTOR, None, cx);
                    })),
            )
    }

    fn image_toolbar(&self, image: &Arc<RenderImage>, cx: &Context<Self>) -> Div {
        let sz = image.size(0);
        let dims = format!("{} × {}", sz.width.0.max(0), sz.height.0.max(0));
        let save_source = acp_chat::ImageSaveSource::FilePath(self.path.to_path_buf());
        let save_title = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("image")
            .to_owned();
        let save_dir = self.path.parent().map(Path::to_path_buf);
        let save_btn: AnyElement = if save_source.supports_svg_export() {
            Button::new("file-preview-image-save")
                .ghost()
                .xsmall()
                .h(px(24.))
                .px_2()
                .rounded(px(6.))
                .tooltip(t("Save As", "另存为"))
                .accessibility_label(t("Save As", "另存为"))
                .child(
                    row()
                        .items_center()
                        .gap_1()
                        .child(Icon::new(Asset::Download).with_size(px(12.)))
                        .child(t("Save As", "另存为"))
                        .child(Icon::new(IconName::ChevronDown).with_size(px(10.))),
                )
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                    acp_chat::append_save_menu_items(
                        menu,
                        save_source.clone(),
                        save_title.clone(),
                        save_dir.clone(),
                    )
                })
                .into_any_element()
        } else {
            let format = save_source.default_format();
            Button::new("file-preview-image-save")
                .ghost()
                .xsmall()
                .h(px(24.))
                .px_2()
                .rounded(px(6.))
                .icon(Icon::new(Asset::Download).with_size(px(12.)))
                .label(t("Save As", "另存为"))
                .tooltip(t("Save As", "另存为"))
                .accessibility_label(t("Save As", "另存为"))
                .on_click(move |_, _, cx| {
                    acp_chat::prompt_save_image(
                        save_source.clone(),
                        save_title.clone(),
                        format,
                        save_dir.clone(),
                        cx,
                    );
                })
                .into_any_element()
        };
        row()
            .justify_center()
            .items_center()
            .flex_shrink_0()
            .gap_3()
            .py_1()
            .px_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(hint(dims, cx))
            .child(self.zoom_controls(false, cx))
            .child(save_btn)
    }

    fn office_selection_buttons(&self, cx: &Context<Self>) -> Vec<Button> {
        if self.selected_office_text().is_none() {
            return Vec::new();
        }
        let annotating = self.annotation_open;
        let theme = cx.theme();
        let annotate_btn = Button::new("office-annotate-selection")
            .ghost()
            .xsmall()
            .h(px(24.))
            .px_2()
            .rounded(px(6.))
            .when(annotating, |b| {
                b.bg(theme.primary.opacity(0.14)).text_color(theme.ring)
            })
            .icon(Asset::MessageSquare)
            .label(t("Annotate", "标注带入"))
            .tooltip(t(
                "Add an annotation note for the selected text and insert into chat",
                "对选中文字添加标注说明并带入会话框",
            ))
            .accessibility_label(t(
                "Annotate selected text and insert into chat",
                "标注选中文字并带入会话框",
            ))
            .on_click(cx.listener(|view, _, window, cx| {
                view.open_office_annotation(false, window, cx);
            }));
        let copy_btn = Button::new("office-copy-selection")
            .ghost()
            .xsmall()
            .h(px(24.))
            .px_2()
            .rounded(px(6.))
            .icon(Asset::Copy)
            .label(t("Copy Selection", "复制选中"))
            .tooltip(t("Copy selected text (Ctrl+C)", "复制选中文本 (Ctrl+C)"))
            .accessibility_label(t("Copy selected text", "复制选中文本"))
            .on_click(cx.listener(|view, _, _, cx| {
                view.copy_selected_office_text(cx);
            }));
        vec![annotate_btn, copy_btn]
    }

    fn render_office_annotation_popover(
        &self,
        floating_near_selection: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.annotation_open || self.selecting_text {
            return None;
        }
        let selected_text = self.current_annotation_selected_text()?;
        let loc = self.office_location_info()?;
        let input = self.annotation_input.as_ref()?.clone();
        let theme = cx.theme();
        let excerpt = compact_selection_excerpt(&selected_text, 48);
        let submitting = self.annotation_submitting;

        let card = col()
            .id("office-annotation-popover")
            .role(Role::Dialog)
            .aria_label(t("Document text annotation", "文档文字标注"))
            .w_full()
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if k.key == "escape" {
                    view.dismiss_office_annotation(true, window, cx);
                    cx.stop_propagation();
                    return;
                }
                let primary = k.modifiers.control || k.modifiers.platform;
                if primary
                    && !k.modifiers.alt
                    && !k.modifiers.shift
                    && k.key.eq_ignore_ascii_case("c")
                    && view
                        .annotation_input
                        .as_ref()
                        .is_none_or(|i| i.read(cx).value().is_empty())
                    && view.copy_selected_office_text(cx)
                {
                    cx.stop_propagation();
                }
            }))
            .child(
                row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .bg(theme.secondary.opacity(0.55))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::FileText)
                                    .with_size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(theme.ring),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.ring)
                                    .child(loc.badge),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(tf!("\"{excerpt}\"", "「{excerpt}」")),
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .items_center()
                            .gap_0p5()
                            .child(
                                Button::new("office-annotation-copy")
                                    .ghost()
                                    .xsmall()
                                    .size(px(22.))
                                    .rounded(px(6.))
                                    .icon(Icon::new(Asset::Copy).with_size(px(12.)))
                                    .tooltip(t(
                                        "Copy selected text (Ctrl+C)",
                                        "复制选中文字 (Ctrl+C)",
                                    ))
                                    .accessibility_label(t("Copy selected text", "复制选中文字"))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.copy_selected_office_text(cx);
                                    })),
                            )
                            .child(
                                Button::new("office-annotation-close")
                                    .ghost()
                                    .xsmall()
                                    .size(px(22.))
                                    .rounded(px(6.))
                                    .icon(Icon::new(Asset::X).with_size(px(12.)))
                                    .tooltip(t("Close annotation (Esc)", "关闭标注 (Esc)"))
                                    .accessibility_label(t("Close annotation", "关闭标注"))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.dismiss_office_annotation(true, window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                row()
                    .items_end()
                    .gap_2()
                    .px_2()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(theme.input)
                            .bg(theme.background)
                            .px_2()
                            .py_1()
                            .child(
                                Textarea::new(&input)
                                    .appearance(false)
                                    .aria_label(t("Annotation note", "标注说明")),
                            ),
                    )
                    .child(
                        Button::new("office-annotation-submit")
                            .primary()
                            .small()
                            .h(px(30.))
                            .px_3()
                            .flex_shrink_0()
                            .rounded(px(8.))
                            .disabled(submitting)
                            .label(if submitting {
                                t("Inserting...", "带入中…")
                            } else {
                                t("Insert", "带入")
                            })
                            .tooltip(t(
                                "Insert into chat (Enter), Shift+Enter for new line",
                                "带入会话框 (Enter)，Shift+Enter 换行",
                            ))
                            .accessibility_label(t(
                                "Insert document annotation into chat",
                                "将文档标注带入会话框",
                            ))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.submit_office_annotation(window, cx);
                            })),
                    ),
            );

        if floating_near_selection {
            let vp = self.viewport_bounds.get();
            let page = self.page_bounds.get();
            let vp_w = f32::from(vp.size.width);
            let vp_h = f32::from(vp.size.height);
            let page_w = f32::from(page.size.width);
            let page_h = f32::from(page.size.height);
            let rects = self.current_office_selection_rects();
            if vp_w > 1.0 && vp_h > 1.0 && page_w > 1.0 && page_h > 1.0 && !rects.is_empty() {
                const STAGE_INSET: f32 = 12.0;
                const EST_POPOVER_H: f32 = 104.0;
                let stage_w = vp_w + STAGE_INSET * 2.0;
                let stage_h = vp_h + STAGE_INSET * 2.0;
                let pop_w = (stage_w - 16.0).clamp(240.0, 360.0);
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for &(x0, y0, x1, y1) in &rects {
                    min_x = min_x.min(x0);
                    min_y = min_y.min(y0);
                    max_x = max_x.max(x1);
                    max_y = max_y.max(y1);
                }
                let off_x = f32::from(page.origin.x - vp.origin.x) + STAGE_INSET;
                let off_y = f32::from(page.origin.y - vp.origin.y) + STAGE_INSET;
                let sel_rect = (
                    (off_x + min_x * page_w).clamp(0.0, stage_w),
                    (off_y + min_y * page_h).clamp(0.0, stage_h),
                    (off_x + max_x * page_w).clamp(0.0, stage_w),
                    (off_y + max_y * page_h).clamp(0.0, stage_h),
                );
                let (left, top) = compute_annotation_popover_position(
                    stage_w,
                    stage_h,
                    sel_rect,
                    pop_w,
                    EST_POPOVER_H,
                );
                return Some(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(pop_w))
                        .child(card)
                        .into_any_element(),
                );
            }
        }

        Some(
            div()
                .absolute()
                .left_3()
                .right_3()
                .bottom_3()
                .flex()
                .justify_center()
                .child(div().w_full().max_w(px(380.)).child(card))
                .into_any_element(),
        )
    }

    fn zoomable_image(
        &self,
        label: &'static str,
        image: &Arc<RenderImage>,
        layer: Option<&Arc<PageTextLayer>>,
        selectable: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let img_size = image.size(0);
        let img_w = img_size.width.0 as f32;
        let img_h = img_size.height.0 as f32;
        let has_text = selectable && layer.is_some_and(|l| !l.spans.is_empty());
        let vp_cell = self.viewport_bounds.clone();
        let page_cell = self.page_bounds.clone();
        let zoom = self.zoom;
        let highlight_color = cx.theme().ring.opacity(0.28);
        let highlight_rects: Vec<(f32, f32, f32, f32)> = if selectable {
            self.text_selection
                .filter(|sel| !sel.is_empty())
                .and_then(|sel| layer.map(|l| selection_rects(l, sel)))
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let overlay = gpui::canvas(
            move |bounds, window, _| {
                let prev = vp_cell.replace(bounds);
                let rect = zoom.image_rect_for_fit(bounds, img_w, img_h);
                page_cell.set(rect.unwrap_or_default());
                if zoom.is_zoomed() && prev != bounds {
                    window.refresh();
                }
                rect
            },
            move |_, rect, window, _| {
                let Some(rect) = rect else {
                    return;
                };
                let rw = f32::from(rect.size.width);
                let rh = f32::from(rect.size.height);
                for &(x0, y0, x1, y1) in &highlight_rects {
                    let left = rect.origin.x + px(x0 * rw);
                    let top = rect.origin.y + px(y0 * rh);
                    let width = px(((x1 - x0) * rw).max(2.0));
                    let height = px(((y1 - y0) * rh).max(2.0));
                    let mut quad = gpui::fill(
                        Bounds::new(point(left, top), size(width, height)),
                        highlight_color,
                    );
                    quad.corner_radii = Corners::all(px(2.));
                    window.paint_quad(quad);
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let rendered_img = if zoom.is_zoomed()
            && let Some(rect) = zoom.image_rect_for_fit(self.viewport_bounds.get(), img_w, img_h)
        {
            let vp = self.viewport_bounds.get();
            img(image.clone())
                .absolute()
                .left(rect.origin.x - vp.origin.x)
                .top(rect.origin.y - vp.origin.y)
                .w(rect.size.width)
                .h(rect.size.height)
        } else {
            img(image.clone()).absolute().inset_0().size_full()
        };

        let is_grabbing = self.pan_drag.is_some();
        let can_pan = zoom.scale > 1.0;

        div()
            .id("file-preview-image")
            .role(Role::Image)
            .aria_label(label)
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .m_3()
            .overflow_hidden()
            .when(is_grabbing, |d| d.cursor_grabbing())
            .when(!is_grabbing && has_text, |d| d.cursor_text())
            .when(!is_grabbing && !has_text && can_pan, |d| d.cursor_grab())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    view.focus.focus(window, cx);
                    if !selectable || event.modifiers.alt {
                        if !selectable && event.click_count >= 2 {
                            if view.zoom.is_zoomed() {
                                view.reset_zoom(cx);
                            } else {
                                view.apply_zoom(2.0, Some(event.position), cx);
                            }
                            return;
                        }
                        if view.zoom.scale > 1.0 {
                            view.pan_drag =
                                Some((MouseButton::Left, event.position, view.zoom.pan));
                            cx.notify();
                        }
                        return;
                    }
                    let rect = view.page_bounds.get();
                    view.selecting_text = false;
                    view.annotation_open = false;
                    view.annotation_submitting = false;
                    view.annotation_task = None;
                    let Some((nx, ny)) = point_in_image_normalized(rect, event.position, false)
                    else {
                        if view.text_selection.take().is_some() {
                            cx.notify();
                        }
                        return;
                    };
                    if event.click_count >= 3 {
                        if view.select_all_office_text(cx) {
                            view.open_office_annotation(true, window, cx);
                        }
                        return;
                    }
                    let Some(layer) = view.current_office_text_layer().cloned() else {
                        return;
                    };
                    let Some(pos) = hit_test_text(&layer, nx, ny) else {
                        if view.text_selection.take().is_some() {
                            cx.notify();
                        }
                        return;
                    };
                    if event.click_count == 2 {
                        let span_len = layer.spans[pos.span].text.chars().count();
                        view.text_selection = Some(PageTextSelection {
                            anchor: TextPos {
                                span: pos.span,
                                char_idx: 0,
                            },
                            focus: TextPos {
                                span: pos.span,
                                char_idx: span_len,
                            },
                        });
                        view.open_office_annotation(true, window, cx);
                    } else {
                        view.text_selection = Some(PageTextSelection {
                            anchor: pos,
                            focus: pos,
                        });
                        view.selecting_text = true;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    view.focus.focus(window, cx);
                    if view.zoom.scale > 1.0 {
                        view.pan_drag = Some((MouseButton::Middle, event.position, view.zoom.pan));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    view.focus.focus(window, cx);
                    if view.zoom.scale > 1.0 {
                        view.pan_drag = Some((MouseButton::Right, event.position, view.zoom.pan));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(move |view, event: &MouseMoveEvent, window, cx| {
                    if let Some((btn, start_pos, start_pan)) = view.pan_drag {
                        if event.pressed_button == Some(btn) {
                            let dx = f32::from(event.position.x - start_pos.x);
                            let dy = f32::from(event.position.y - start_pos.y);
                            let container = view.viewport_bounds.get();
                            let (base_w, base_h) = view.zoom_base_size(container);
                            if view.zoom.set_pan_clamped(
                                (start_pan.0 + dx, start_pan.1 + dy),
                                container,
                                base_w,
                                base_h,
                            ) {
                                cx.notify();
                            }
                            return;
                        }
                        view.pan_drag = None;
                        cx.notify();
                    }
                    if !selectable || !view.selecting_text {
                        return;
                    }
                    if event.pressed_button != Some(MouseButton::Left) {
                        view.selecting_text = false;
                        if view.selected_office_text().is_some() {
                            view.open_office_annotation(true, window, cx);
                        } else if view.text_selection.take().is_some() {
                            cx.notify();
                        }
                        return;
                    }
                    let Some(mut sel) = view.text_selection else {
                        return;
                    };
                    let rect = view.page_bounds.get();
                    let Some((nx, ny)) = point_in_image_normalized(rect, event.position, true)
                    else {
                        return;
                    };
                    let Some(layer) = view.current_office_text_layer().cloned() else {
                        return;
                    };
                    if let Some(pos) = hit_test_text(&layer, nx, ny)
                        && sel.focus != pos
                    {
                        sel.focus = pos;
                        view.text_selection = Some(sel);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if view.pan_drag.take().is_some() {
                        cx.notify();
                    }
                    if view.selecting_text {
                        view.selecting_text = false;
                        if view.selected_office_text().is_some() {
                            view.open_office_annotation(true, window, cx);
                        } else if view.text_selection.take().is_some() {
                            cx.notify();
                        }
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if view.pan_drag.take().is_some() {
                        cx.notify();
                    }
                    if view.selecting_text {
                        view.selecting_text = false;
                        if view.selected_office_text().is_some() {
                            view.open_office_annotation(true, window, cx);
                        } else if view.text_selection.take().is_some() {
                            cx.notify();
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|view, _, _, cx| {
                    if view.pan_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|view, _, _, cx| {
                    if view.pan_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(rendered_img)
            .child(overlay)
    }

    fn page_controls(
        &self,
        id_prefix: &'static str,
        label: String,
        (prev_label, next_label): (&'static str, &'static str),
        (index, count): (usize, usize),
        selectable: bool,
        cx: &Context<Self>,
    ) -> Div {
        let prev_btn = Button::new(SharedString::from(format!("{id_prefix}-previous")))
            .ghost()
            .small()
            .icon(IconName::ChevronLeft)
            .tooltip(prev_label)
            .accessibility_label(prev_label)
            .disabled(self.loading || step_index(index, count, -1).is_none())
            .on_click(cx.listener(|view, _, _, cx| {
                view.step_page(-1, cx);
            }));
        let next_btn = Button::new(SharedString::from(format!("{id_prefix}-next")))
            .ghost()
            .small()
            .icon(IconName::ChevronRight)
            .tooltip(next_label)
            .accessibility_label(next_label)
            .disabled(self.loading || step_index(index, count, 1).is_none())
            .on_click(cx.listener(|view, _, _, cx| {
                view.step_page(1, cx);
            }));
        row()
            .justify_center()
            .items_center()
            .flex_shrink_0()
            .gap_2()
            .py_1()
            .px_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(prev_btn)
            .child(hint(label, cx))
            .child(next_btn)
            .child(self.zoom_controls(selectable, cx))
    }

    fn pdf_pager(&self, pdf: &PdfPreview, cx: &Context<Self>) -> Div {
        self.page_controls(
            "pdf",
            tf!(
                "Page {} of {}",
                "第 {} 页，共 {} 页",
                pdf.index + 1,
                pdf.count
            ),
            (t("Previous Page", "上一页"), t("Next Page", "下一页")),
            (pdf.index as usize, pdf.count as usize),
            false,
            cx,
        )
    }

    fn word_pager(&self, word: &WordPreview, cx: &Context<Self>) -> Div {
        self.page_controls(
            "word",
            tf!(
                "Page {} of {}",
                "第 {} 页，共 {} 页",
                word.pdf.index + 1,
                word.pdf.count
            ),
            (t("Previous Page", "上一页"), t("Next Page", "下一页")),
            (word.pdf.index as usize, word.pdf.count as usize),
            true,
            cx,
        )
        .children(self.office_selection_buttons(cx))
    }

    fn presentation_pager(&self, deck: &PresentationPreview, cx: &Context<Self>) -> Div {
        self.page_controls(
            "pptx",
            tf!(
                "Slide {} of {}",
                "第 {} 张，共 {} 张",
                deck.index + 1,
                deck.count
            ),
            (t("Previous Slide", "上一张"), t("Next Slide", "下一张")),
            (deck.index, deck.count),
            true,
            cx,
        )
        .children(self.office_selection_buttons(cx))
    }

    fn spreadsheet_tabs(&self, sheet: &SpreadsheetPreview, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let tabs = sheet.sheets.iter().enumerate().map(|(idx, tab)| {
            let active = idx == sheet.active;
            let name = tab.name.clone();
            let tip = name.clone();
            let sheet_clone = sheet.clone();
            Button::new(("xlsx-sheet-tab", idx))
                .ghost()
                .xsmall()
                .h(px(24.))
                .px_2()
                .rounded(px(6.))
                .flex_shrink_0()
                .disabled(self.loading || active)
                .when(active, |b| {
                    b.bg(theme.secondary).border_1().border_color(theme.border)
                })
                .tooltip(tip)
                .child(
                    div()
                        .max_w(px(140.))
                        .truncate()
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(name),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    let sheet = sheet_clone.clone();
                    view.load(
                        move || {
                            sheet
                                .select_sheet(idx)
                                .map(|s| Content::Office(OfficePreview::Spreadsheet(s)))
                        },
                        cx,
                    );
                }))
        });
        row()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .child(
                row()
                    .id("xlsx-sheet-tabs")
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .gap_1()
                    .children(tabs),
            )
            .child(self.zoom_controls(true, cx))
            .children(self.office_selection_buttons(cx))
    }

    #[cfg(windows)]
    fn render_video(&self, video: &VideoPreview, cx: &Context<Self>) -> Div {
        let snapshot = video.snapshot();
        if let Some(error) = &snapshot.error {
            return col()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .p_3()
                .child(error_message("video-preview-error", error, cx));
        }
        let theme = cx.theme();
        let duration_secs = snapshot.duration.as_secs_f64();
        let position_secs = snapshot.position.as_secs_f64();
        let progress = if duration_secs > 0.0 {
            (position_secs / duration_secs).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let time_label = format!(
            "{} / {}",
            format_media_time(snapshot.position),
            format_media_time(snapshot.duration)
        );
        let rate_label = format_playback_rate(snapshot.rate);
        let res_label = (snapshot.width > 0 && snapshot.height > 0)
            .then(|| format!("{}×{}", snapshot.width, snapshot.height));

        let video_canvas_click = video.clone();
        let canvas_el = div()
            .id("file-preview-video")
            .role(Role::Group)
            .aria_label(t("Video preview", "视频预览"))
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .m_3()
            .rounded(px(10.))
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .cursor_pointer()
            .on_click(move |_, _, _| video_canvas_click.toggle_play())
            .when_some(self.video_frame.as_ref(), |d, frame| {
                d.child(
                    img(frame.clone())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded(px(9.)),
                )
            })
            .when(self.video_frame.is_none(), |d| {
                d.flex()
                    .items_center()
                    .justify_center()
                    .child(hint(t("Loading video frame...", "正在加载画面…"), cx))
            })
            .when(!snapshot.playing, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(9.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(hsla(0., 0., 0., 0.18))
                        .child(
                            div()
                                .size(px(46.))
                                .rounded_full()
                                .bg(hsla(0., 0., 0.08, 0.72))
                                .border_1()
                                .border_color(hsla(0., 0., 1., 0.28))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(Asset::Play)
                                        .with_size(px(20.))
                                        .text_color(hsla(0., 0., 1., 0.95)),
                                ),
                        ),
                )
            });

        let bounds_cell = self.seek_bounds.clone();
        let bounds_down = self.seek_bounds.clone();
        let bounds_move = self.seek_bounds.clone();
        let video_down = video.clone();
        let video_move = video.clone();
        let seek_bar = div()
            .id("video-seek-bar")
            .relative()
            .w_full()
            .h(px(18.))
            .px_3()
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                cx.stop_propagation();
                if let Some(frac) = seek_fraction_at(bounds_down.get(), event.position.x) {
                    video_down.seek_fraction(frac);
                }
            })
            .on_mouse_move(move |event, _, _| {
                if event.pressed_button == Some(MouseButton::Left)
                    && let Some(frac) = seek_fraction_at(bounds_move.get(), event.position.x)
                {
                    video_move.seek_fraction(frac);
                }
            })
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(theme.secondary)
                    .child(
                        gpui::canvas(
                            move |bounds, _, _| {
                                bounds_cell.set(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(relative(progress))
                            .rounded_full()
                            .bg(theme.ring),
                    ),
            );

        let video_play = video.clone();
        let video_rate = video.clone();
        let video_loop = video.clone();
        let video_mute = video.clone();
        let controls = row()
            .w_full()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_1()
            .justify_between()
            .child(
                row()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Button::new("video-play-toggle")
                            .ghost()
                            .xsmall()
                            .size(px(26.))
                            .rounded(px(6.))
                            .icon(if snapshot.playing {
                                Asset::Pause
                            } else if snapshot.ended {
                                Asset::RotateCcw
                            } else {
                                Asset::Play
                            })
                            .tooltip(if snapshot.playing {
                                t("Pause", "暂停")
                            } else if snapshot.ended {
                                t("Replay", "重播")
                            } else {
                                t("Play", "播放")
                            })
                            .accessibility_label(if snapshot.playing {
                                t("Pause", "暂停")
                            } else if snapshot.ended {
                                t("Replay", "重播")
                            } else {
                                t("Play", "播放")
                            })
                            .on_click(move |_, _, _| video_play.toggle_play()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(time_label),
                    )
                    .when_some(res_label, |r, res| {
                        r.child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground.opacity(0.75))
                                .child(res),
                        )
                    }),
            )
            .child(
                row()
                    .gap_0p5()
                    .flex_shrink_0()
                    .child(
                        Button::new("video-playback-rate")
                            .ghost()
                            .xsmall()
                            .h(px(24.))
                            .px_1p5()
                            .rounded(px(6.))
                            .label(rate_label)
                            .tooltip(t("Playback speed", "切换倍速"))
                            .accessibility_label(t("Playback speed", "切换倍速"))
                            .on_click(move |_, _, _| video_rate.cycle_rate()),
                    )
                    .child(
                        Button::new("video-loop-toggle")
                            .ghost()
                            .xsmall()
                            .size(px(24.))
                            .rounded(px(6.))
                            .icon(Icon::new(Asset::Repeat).with_size(px(13.)).text_color(
                                if snapshot.looping {
                                    theme.ring
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .tooltip(if snapshot.looping {
                                t("Disable loop", "关闭循环播放")
                            } else {
                                t("Enable loop", "开启循环播放")
                            })
                            .accessibility_label(t("Toggle loop", "切换循环播放"))
                            .on_click(move |_, _, _| video_loop.toggle_loop()),
                    )
                    .child(
                        Button::new("video-mute-toggle")
                            .ghost()
                            .xsmall()
                            .size(px(24.))
                            .rounded(px(6.))
                            .icon(if snapshot.muted {
                                Asset::VolumeX
                            } else {
                                Asset::Volume2
                            })
                            .tooltip(if snapshot.muted {
                                t("Unmute", "取消静音")
                            } else {
                                t("Mute", "静音")
                            })
                            .accessibility_label(if snapshot.muted {
                                t("Unmute", "取消静音")
                            } else {
                                t("Mute", "静音")
                            })
                            .on_click(move |_, _, _| video_mute.toggle_mute()),
                    ),
            );

        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(canvas_el)
            .child(
                col()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt_1()
                    .child(seek_bar)
                    .child(controls),
            )
    }
}

impl Render for FilePreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.annotation_open {
            let input = self.ensure_annotation_input(window, cx);
            if self.annotation_needs_focus {
                self.annotation_needs_focus = false;
                window.defer(cx, move |window, cx| {
                    input.update(cx, |i, cx| i.focus(window, cx));
                });
            }
        }
        let content = col().flex_1().min_h_0().min_w_0().overflow_hidden();
        match &self.content {
            None => content.child(status(t("Loading file...", "正在读取文件…"), cx)),
            Some(Err(error)) => content.child(div().p_3().child(error_message(
                "file-preview-error",
                error,
                cx,
            ))),
            Some(Ok(Content::Info { size, extension })) => {
                let file_type = if extension.is_empty() {
                    t("No extension", "无扩展名").to_owned()
                } else {
                    format!(".{extension}")
                };
                content.child(status(t("File Info", "文件信息"), cx).child(hint(
                    tf!("{file_type} · {size} bytes", "{file_type} · {size} 字节"),
                    cx,
                )))
            }
            Some(Ok(Content::Text {
                text, truncated, ..
            })) => {
                let editable = !*truncated;
                let text = text.clone();
                let is_truncated = *truncated;
                let content = if self.is_markdown() && !self.show_markdown_source {
                    let display_text = self
                        .editor
                        .as_ref()
                        .map(|e| e.read(cx).value().to_string())
                        .unwrap_or_else(|| text.clone());
                    if display_text.is_empty() {
                        content.child(status(t("Empty file", "空文件"), cx))
                    } else {
                        let state = self
                            .markdown
                            .get_or_insert_with(|| {
                                cx.new(|cx| TextViewState::markdown(&display_text, cx))
                            })
                            .clone();
                        content.child(self.markdown(&state, cx))
                    }
                } else {
                    if self.editor.is_none() {
                        let normalized = text.replace("\r\n", "\n");
                        let editor = cx.new(|cx| {
                            EditorState::new(window, cx)
                                .language(preview_language(&self.path))
                                .default_value(normalized)
                                .soft_wrap(false)
                        });
                        self.saved_text = editor.read(cx).value().to_string();
                        let sub = cx.subscribe(&editor, |view, editor, event: &InputEvent, cx| {
                            if matches!(event, InputEvent::Change) {
                                let dirty =
                                    editor.read(cx).value().as_ref() != view.saved_text.as_str();
                                if view.dirty != dirty || view.save_error.is_some() {
                                    view.dirty = dirty;
                                    view.save_error = None;
                                    if !dirty && view.externally_modified {
                                        view.check_for_changes(true, cx);
                                    }
                                    cx.notify();
                                }
                            }
                        });
                        self.editor = Some(editor);
                        self.editor_sub = Some(sub);
                    }
                    let editor = self.editor.as_ref().expect("editor initialized").clone();
                    if !self.loading
                        && !self.checking
                        && let Some(line) = self.line.take()
                    {
                        let line = line.min(text.lines().count().saturating_sub(1) as u32);
                        let editor_jump = editor.clone();
                        window.defer(cx, move |window, cx| {
                            editor_jump.update(cx, |editor, cx| {
                                editor.set_cursor_position(Position::new(line, 0), window, cx);
                            });
                        });
                    }
                    content.child(
                        div().flex_1().min_h_0().min_w_0().child(
                            Editor::new(&editor)
                                .aria_label(t("File content", "文件内容"))
                                .readonly(!editable)
                                .bordered(false)
                                .appearance(false)
                                .h(relative(1.))
                                .size_full(),
                        ),
                    )
                };
                content
                    .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                        let k = &event.keystroke;
                        if (k.modifiers.control || k.modifiers.platform)
                            && !k.modifiers.alt
                            && !k.modifiers.shift
                            && k.key.eq_ignore_ascii_case("s")
                            && view.can_edit_text()
                        {
                            view.save(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .when_some(self.save_error.as_deref(), |d, err| {
                        d.child(
                            div()
                                .px_3()
                                .py_1p5()
                                .border_t_1()
                                .border_color(cx.theme().border)
                                .child(error_message("file-save-error", err, cx)),
                        )
                    })
                    .when(self.externally_modified && self.dirty, |d| {
                        d.child(
                            row()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_3()
                                .py_1p5()
                                .border_t_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().secondary.opacity(0.6))
                                .child(hint(
                                    t(
                                        "File changed on disk; keeping unsaved edits",
                                        "文件已在外部修改，当前保留未保存改动",
                                    ),
                                    cx,
                                ))
                                .child(
                                    Button::new("preview-external-reload")
                                        .ghost()
                                        .xsmall()
                                        .h(px(24.))
                                        .px_2()
                                        .rounded(px(6.))
                                        .icon(Asset::RotateCcw)
                                        .label(t("Reload", "重新加载"))
                                        .disabled(self.saving)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.revert(cx);
                                        })),
                                ),
                        )
                    })
                    .when(is_truncated, |d| {
                        d.child(div().px_3().py_2().child(hint(
                            t(
                                "File exceeds 1 MiB; showing a read-only preview of the beginning",
                                "文件超过 1 MiB，仅只读预览前部内容",
                            ),
                            cx,
                        )))
                    })
            }
            Some(Ok(Content::Image(image))) => {
                let menu_source = acp_chat::ImageSaveSource::FilePath(self.path.to_path_buf());
                let menu_title = self
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("image")
                    .to_owned();
                let menu_dir = self.path.parent().map(Path::to_path_buf);
                content
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::handle_image_key_down))
                    .on_scroll(cx.listener(Self::handle_preview_wheel))
                    .child(
                        self.zoomable_image(t("Image preview", "图片预览"), image, None, false, cx)
                            .context_menu(move |menu, _, _| {
                                acp_chat::append_save_menu_items(
                                    menu,
                                    menu_source.clone(),
                                    menu_title.clone(),
                                    menu_dir.clone(),
                                )
                            }),
                    )
                    .child(self.image_toolbar(image, cx))
            }
            Some(Ok(Content::Pdf(pdf))) => content
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::handle_image_key_down))
                .on_scroll(cx.listener(Self::handle_preview_wheel))
                .child(self.zoomable_image(t("PDF page", "PDF 页面"), &pdf.image, None, false, cx))
                .child(self.pdf_pager(pdf, cx)),
            Some(Ok(Content::Office(office))) if self.show_office_text => {
                let md = office.markdown().to_owned();
                if md.trim().is_empty() {
                    content.child(status(
                        t("No displayable text extracted", "未提取到可显示的文本内容"),
                        cx,
                    ))
                } else {
                    let state = if let Some(existing) = &self.office_markdown {
                        existing.clone()
                    } else {
                        let created = cx.new(|cx| TextViewState::markdown(&md, cx));
                        let sub = cx.observe(&created, |view, state, cx| {
                            if !view.show_office_text {
                                return;
                            }
                            let s = state.read(cx);
                            if s.is_selecting() {
                                return;
                            }
                            let selected = s.selected_text();
                            let trimmed = selected.trim();
                            if !trimmed.is_empty()
                                && view.office_text_quote.as_deref() != Some(trimmed)
                            {
                                view.office_text_quote = Some(trimmed.to_owned());
                                view.annotation_open = true;
                                cx.notify();
                            }
                        });
                        self.office_markdown = Some(created.clone());
                        self.office_markdown_sub = Some(sub);
                        created
                    };
                    let popover = self.render_office_annotation_popover(false, cx);
                    let stage = col()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            col()
                                .flex_1()
                                .min_h_0()
                                .min_w_0()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, _, cx| {
                                        if view.office_text_quote.take().is_some()
                                            || view.annotation_open
                                        {
                                            view.annotation_open = false;
                                            cx.notify();
                                        }
                                    }),
                                )
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        view.capture_office_text_view_selection(window, cx);
                                    }),
                                )
                                .on_mouse_up_out(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        view.capture_office_text_view_selection(window, cx);
                                    }),
                                )
                                .child(self.markdown(&state, cx)),
                        )
                        .children(popover);
                    content.child(stage)
                }
            }
            Some(Ok(Content::Office(OfficePreview::Word(word)))) => {
                let stage = col()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.zoomable_image(
                        t("Word page", "Word 页面"),
                        &word.pdf.image,
                        word.text_layer(),
                        true,
                        cx,
                    ))
                    .children(self.render_office_annotation_popover(true, cx));
                content
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::handle_office_key_down))
                    .on_scroll(cx.listener(Self::handle_preview_wheel))
                    .child(stage)
                    .child(self.word_pager(word, cx))
            }
            Some(Ok(Content::Office(OfficePreview::Presentation(deck)))) => {
                let stage = col()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.zoomable_image(
                        t("Slide", "幻灯片"),
                        &deck.image,
                        Some(&deck.text_layer),
                        true,
                        cx,
                    ))
                    .children(self.render_office_annotation_popover(true, cx));
                content
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::handle_office_key_down))
                    .on_scroll(cx.listener(Self::handle_preview_wheel))
                    .child(stage)
                    .child(self.presentation_pager(deck, cx))
            }
            Some(Ok(Content::Office(OfficePreview::Spreadsheet(sheet)))) => {
                let body = match &sheet.image {
                    Some(image) => self.zoomable_image(
                        t("Worksheet", "工作表"),
                        image,
                        Some(&sheet.text_layer),
                        true,
                        cx,
                    ),
                    None => status(t("This worksheet is empty", "此工作表为空"), cx)
                        .id("xlsx-empty-sheet"),
                }
                .on_scroll(cx.listener(Self::handle_preview_wheel));
                let stage = col()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(body)
                    .children(self.render_office_annotation_popover(true, cx));
                content
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::handle_office_key_down))
                    .child(stage)
                    .when(sheet.truncated, |d| {
                        d.child(div().px_3().py_1().child(hint(
                            t(
                                "Sheet is large; previewing the top-left area only. Open with the default app to view all.",
                                "表格较大，仅预览前部区域；完整内容请用默认应用打开",
                            ),
                            cx,
                        )))
                    })
                    .child(self.spreadsheet_tabs(sheet, cx))
            }
            #[cfg(windows)]
            Some(Ok(Content::Video(video))) => self.render_video(video, cx),
        }
    }
}

fn drop_content_images(content: Content, cx: &mut App) {
    match content {
        Content::Image(image) => cx.drop_image(image, None),
        Content::Pdf(pdf) => cx.drop_image(pdf.image, None),
        Content::Office(OfficePreview::Word(word)) => cx.drop_image(word.pdf.image, None),
        Content::Office(OfficePreview::Presentation(deck)) => cx.drop_image(deck.image, None),
        Content::Office(OfficePreview::Spreadsheet(sheet)) => {
            if let Some(image) = sheet.image {
                cx.drop_image(image, None);
            }
        }
        #[cfg(windows)]
        Content::Video(_) => {}
        Content::Text { .. } | Content::Info { .. } => {}
    }
}

fn contained_image_rect(
    container: Bounds<Pixels>,
    img_w: f32,
    img_h: f32,
) -> Option<Bounds<Pixels>> {
    let cw = f32::from(container.size.width);
    let ch = f32::from(container.size.height);
    if cw <= 0.0 || ch <= 0.0 || img_w <= 0.0 || img_h <= 0.0 {
        return None;
    }
    let scale = (cw / img_w).min(ch / img_h);
    let w = img_w * scale;
    let h = img_h * scale;
    let x = container.origin.x + px((cw - w) * 0.5);
    let y = container.origin.y + px((ch - h) * 0.5);
    Some(Bounds::new(point(x, y), size(px(w), px(h))))
}

fn point_in_image_normalized(
    rect: Bounds<Pixels>,
    pos: Point<Pixels>,
    clamp: bool,
) -> Option<(f32, f32)> {
    let rw = f32::from(rect.size.width);
    let rh = f32::from(rect.size.height);
    if rw <= 1.0 || rh <= 1.0 {
        return None;
    }
    let nx = (f32::from(pos.x) - f32::from(rect.origin.x)) / rw;
    let ny = (f32::from(pos.y) - f32::from(rect.origin.y)) / rh;
    if clamp {
        Some((nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0)))
    } else if (0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny) {
        Some((nx, ny))
    } else {
        None
    }
}

fn char_visual_width(ch: char) -> f32 {
    if ch.is_ascii() {
        match ch {
            ' ' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' | '`' | 'i' | 'l' | 'I' | '1' => 0.6,
            'W' | 'M' | 'm' | 'w' => 1.3,
            _ => 1.0,
        }
    } else {
        let code = ch as u32;
        let is_wide = matches!(
            code,
            0x1100..=0x115F
                | 0x2E80..=0x303E
                | 0x3040..=0xA4CF
                | 0xAC00..=0xD7A3
                | 0xF900..=0xFAFF
                | 0xFE10..=0xFE6F
                | 0xFF00..=0xFF60
                | 0xFFE0..=0xFFE6
                | 0x20000..=0x2FFFD
        );
        if is_wide { 2.0 } else { 1.1 }
    }
}

fn span_char_offsets(span: &TextSpan) -> (Vec<f32>, f32) {
    let mut offsets = Vec::with_capacity(span.text.chars().count() + 1);
    let mut acc = 0.0f32;
    offsets.push(0.0);
    for ch in span.text.chars() {
        acc += char_visual_width(ch);
        offsets.push(acc);
    }
    (offsets, acc)
}

fn hit_test_text(layer: &PageTextLayer, nx: f32, ny: f32) -> Option<TextPos> {
    if layer.spans.is_empty() {
        return None;
    }
    let mut best_idx = 0usize;
    let mut best_score = (f32::INFINITY, f32::INFINITY, f32::INFINITY);
    for (idx, span) in layer.spans.iter().enumerate() {
        let dy = if ny < span.top {
            span.top - ny
        } else if ny > span.bottom {
            ny - span.bottom
        } else {
            0.0
        };
        let dx = if nx < span.left {
            span.left - nx
        } else if nx > span.right {
            nx - span.right
        } else {
            0.0
        };
        let cy = ((span.top + span.bottom) * 0.5 - ny).abs();
        let score = (dy, dx, cy);
        if score < best_score {
            best_score = score;
            best_idx = idx;
        }
    }
    let span = &layer.spans[best_idx];
    let (offsets, total) = span_char_offsets(span);
    let char_count = offsets.len() - 1;
    let width = span.right - span.left;
    let char_idx = if char_count == 0 || width <= 1e-6 || total <= 0.0 || nx <= span.left {
        0
    } else if nx >= span.right {
        char_count
    } else {
        let target = ((nx - span.left) / width).clamp(0.0, 1.0) * total;
        let mut idx = 0usize;
        for i in 0..char_count {
            let mid = (offsets[i] + offsets[i + 1]) * 0.5;
            if target >= mid {
                idx = i + 1;
            } else {
                break;
            }
        }
        idx
    };
    Some(TextPos {
        span: best_idx,
        char_idx,
    })
}

fn selection_rects(layer: &PageTextLayer, sel: PageTextSelection) -> Vec<(f32, f32, f32, f32)> {
    let (start, end) = sel.ordered();
    if start == end || layer.spans.is_empty() {
        return Vec::new();
    }
    let last_span = end.span.min(layer.spans.len() - 1);
    let mut rects = Vec::new();
    for (span_idx, span) in layer.spans[..=last_span]
        .iter()
        .enumerate()
        .skip(start.span)
    {
        let (offsets, total) = span_char_offsets(span);
        let n = offsets.len() - 1;
        if n == 0 || total <= 0.0 {
            continue;
        }
        let c0 = if span_idx == start.span {
            start.char_idx.min(n)
        } else {
            0
        };
        let c1 = if span_idx == end.span {
            end.char_idx.min(n)
        } else {
            n
        };
        if c0 >= c1 {
            continue;
        }
        let f0 = offsets[c0] / total;
        let f1 = offsets[c1] / total;
        let w = span.right - span.left;
        let x0 = span.left + w * f0;
        let x1 = span.left + w * f1;
        rects.push((x0, span.top, x1, span.bottom));
    }
    rects
}

fn extract_selected_text(layer: &PageTextLayer, sel: PageTextSelection) -> String {
    let (start, end) = sel.ordered();
    if start == end || layer.spans.is_empty() {
        return String::new();
    }
    let last_span = end.span.min(layer.spans.len() - 1);
    let mut out = String::new();
    let mut pending_sep = "";
    for (span_idx, span) in layer.spans[..=last_span]
        .iter()
        .enumerate()
        .skip(start.span)
    {
        let chars: Vec<char> = span.text.chars().collect();
        let n = chars.len();
        let c0 = if span_idx == start.span {
            start.char_idx.min(n)
        } else {
            0
        };
        let c1 = if span_idx == end.span {
            end.char_idx.min(n)
        } else {
            n
        };
        if c0 < c1 {
            if !out.is_empty() {
                out.push_str(pending_sep);
            }
            out.extend(&chars[c0..c1]);
            pending_sep = span.break_after;
        } else if !out.is_empty() && span.break_after == "\n" {
            pending_sep = "\n";
        }
    }
    out
}

#[cfg(windows)]
fn seek_fraction_at(bounds: Bounds<Pixels>, x: Pixels) -> Option<f64> {
    let width = f32::from(bounds.size.width);
    if width <= 1.0 {
        return None;
    }
    let rel = (f32::from(x) - f32::from(bounds.left())) / width;
    Some(f64::from(rel.clamp(0.0, 1.0)))
}

#[cfg(windows)]
fn format_media_time(duration: Duration) -> String {
    let total = duration.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

#[cfg(windows)]
fn format_playback_rate(rate: f64) -> String {
    if (rate - rate.round()).abs() < 0.01 {
        format!("{}×", rate.round() as u32)
    } else {
        format!("{rate:.2}×").replace("0×", "×")
    }
}

fn preview_language(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    match name.as_str() {
        "cmakelists.txt" => "cmake".into(),
        "containerfile" => "dockerfile".into(),
        _ => path
            .extension()
            .map_or(name, |ext| ext.to_string_lossy().to_ascii_lowercase()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OfficeAnnotationLocation {
    badge: String,
    location: String,
    summary: String,
}

const MAX_OFFICE_ANNOTATION_QUOTE_CHARS: usize = 8_000;

fn compact_selection_excerpt(text: &str, max_chars: usize) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn format_office_annotation_reference(path: &Path, location: &str, selected_text: &str) -> String {
    let display_path = dunce::simplified(path);
    let file_name = display_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| display_path.display().to_string());
    let trimmed = selected_text.trim();
    let total_chars = trimmed.chars().count();
    let quote_body = if total_chars > MAX_OFFICE_ANNOTATION_QUOTE_CHARS {
        let truncated: String = trimmed
            .chars()
            .take(MAX_OFFICE_ANNOTATION_QUOTE_CHARS)
            .collect();
        tf!(
            "{truncated}... ({total_chars} chars total, truncated)",
            "{truncated}…（共 {total_chars} 字，已截断）"
        )
    } else {
        trimmed.to_owned()
    };

    let mut lines = vec![tf!(
        "Document Annotation: \"{file_name}\" ({})",
        "文档标注：「{file_name}」({})",
        display_path.display()
    )];
    if !location.trim().is_empty() {
        lines.push(tf!("Location: {}", "位置：{}", location.trim()));
    }
    if !quote_body.is_empty() {
        lines.push(t("Selected text:", "选中文字：").to_owned());
        for line in quote_body.lines() {
            if line.is_empty() {
                lines.push(">".to_owned());
            } else {
                lines.push(format!("> {line}"));
            }
        }
    }
    lines.join("\n")
}

fn build_office_annotation_context(
    path: &Path,
    loc: &OfficeAnnotationLocation,
    selected_text: &str,
) -> ContextAttachment {
    ContextAttachment {
        label: t("Document Annotation", "文档标注").to_owned(),
        summary: loc.summary.clone(),
        content: format_office_annotation_reference(path, &loc.location, selected_text),
    }
}

fn hsla_to_rgba_u8(color: Hsla, alpha_override: f32) -> [u8; 4] {
    let rgba = color.to_rgb();
    [
        (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (alpha_override.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn crop_office_selection_png(
    image: &RenderImage,
    highlight_rects: &[(f32, f32, f32, f32)],
    highlight_rgba: [u8; 4],
) -> Option<Vec<u8>> {
    if highlight_rects.is_empty() {
        return None;
    }
    let sz = image.size(0);
    let img_w = u32::try_from(sz.width.0).ok()?;
    let img_h = u32::try_from(sz.height.0).ok()?;
    if img_w == 0 || img_h == 0 {
        return None;
    }
    let bgra = image.as_bytes(0)?;
    if bgra.len() < (img_w as usize) * (img_h as usize) * 4 {
        return None;
    }

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &(x0, y0, x1, y1) in highlight_rects {
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            continue;
        }
        let lx = x0.min(x1).clamp(0.0, 1.0);
        let rx = x0.max(x1).clamp(0.0, 1.0);
        let ty = y0.min(y1).clamp(0.0, 1.0);
        let by = y0.max(y1).clamp(0.0, 1.0);
        if rx <= lx || by <= ty {
            continue;
        }
        min_x = min_x.min(lx);
        min_y = min_y.min(ty);
        max_x = max_x.max(rx);
        max_y = max_y.max(by);
    }
    if !min_x.is_finite() || !min_y.is_finite() || max_x <= min_x || max_y <= min_y {
        return None;
    }

    let fw = img_w as f32;
    let fh = img_h as f32;
    let pad_x = (fw * 0.04).clamp(32.0, 96.0);
    let pad_y = (fh * 0.035).clamp(28.0, 84.0);
    let mut x0 = (min_x * fw - pad_x).floor();
    let mut y0 = (min_y * fh - pad_y).floor();
    let mut x1 = (max_x * fw + pad_x).ceil();
    let mut y1 = (max_y * fh + pad_y).ceil();

    let min_crop_w = 240.0_f32.min(fw);
    let min_crop_h = 100.0_f32.min(fh);
    if x1 - x0 < min_crop_w {
        let extra = (min_crop_w - (x1 - x0)) * 0.5;
        x0 -= extra;
        x1 += extra;
    }
    if y1 - y0 < min_crop_h {
        let extra = (min_crop_h - (y1 - y0)) * 0.5;
        y0 -= extra;
        y1 += extra;
    }
    if x0 < 0.0 {
        x1 = (x1 - x0).min(fw);
        x0 = 0.0;
    }
    if y0 < 0.0 {
        y1 = (y1 - y0).min(fh);
        y0 = 0.0;
    }
    if x1 > fw {
        x0 = (x0 - (x1 - fw)).max(0.0);
        x1 = fw;
    }
    if y1 > fh {
        y0 = (y0 - (y1 - fh)).max(0.0);
        y1 = fh;
    }

    let cx0 = (x0.floor().max(0.0) as u32).min(img_w);
    let cy0 = (y0.floor().max(0.0) as u32).min(img_h);
    let cx1 = (x1.ceil().max(0.0) as u32).min(img_w);
    let cy1 = (y1.ceil().max(0.0) as u32).min(img_h);
    if cx1 <= cx0 || cy1 <= cy0 {
        return None;
    }

    let crop_w = cx1 - cx0;
    let crop_h = cy1 - cy0;
    let mut rgba = RgbaImage::new(crop_w, crop_h);
    let raw: &mut [u8] = rgba.as_mut();
    let stride = img_w as usize * 4;
    for row_idx in 0..crop_h as usize {
        let src_row = (cy0 as usize + row_idx) * stride + cx0 as usize * 4;
        let dst_row = row_idx * crop_w as usize * 4;
        for col_idx in 0..crop_w as usize {
            let s = src_row + col_idx * 4;
            let d = dst_row + col_idx * 4;
            // RenderImage stores pixels in BGRA order; convert to RGBA for PNG.
            raw[d] = bgra[s + 2];
            raw[d + 1] = bgra[s + 1];
            raw[d + 2] = bgra[s];
            raw[d + 3] = bgra[s + 3];
        }
    }

    let [hr, hg, hb, ha] = highlight_rgba;
    if ha > 0 {
        let alpha = f32::from(ha) / 255.0;
        let inv = 1.0 - alpha;
        for &(rx0, ry0, rx1, ry1) in highlight_rects {
            if !rx0.is_finite() || !ry0.is_finite() || !rx1.is_finite() || !ry1.is_finite() {
                continue;
            }
            let px0 = ((rx0.min(rx1).clamp(0.0, 1.0) * fw).floor() as u32).clamp(cx0, cx1) - cx0;
            let py0 = ((ry0.min(ry1).clamp(0.0, 1.0) * fh).floor() as u32).clamp(cy0, cy1) - cy0;
            let px1 = ((rx0.max(rx1).clamp(0.0, 1.0) * fw).ceil() as u32).clamp(cx0, cx1) - cx0;
            let py1 = ((ry0.max(ry1).clamp(0.0, 1.0) * fh).ceil() as u32).clamp(cy0, cy1) - cy0;
            for py in py0..py1 {
                let row_base = py as usize * crop_w as usize * 4;
                for px in px0..px1 {
                    let idx = row_base + px as usize * 4;
                    raw[idx] = (f32::from(raw[idx]) * inv + f32::from(hr) * alpha).round() as u8;
                    raw[idx + 1] =
                        (f32::from(raw[idx + 1]) * inv + f32::from(hg) * alpha).round() as u8;
                    raw[idx + 2] =
                        (f32::from(raw[idx + 2]) * inv + f32::from(hb) * alpha).round() as u8;
                }
            }
        }
    }

    let mut out = Vec::new();
    let encoder = PngEncoder::new(Cursor::new(&mut out));
    encoder
        .write_image(
            rgba.as_raw(),
            crop_w,
            crop_h,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(out)
}

fn compute_annotation_popover_position(
    stage_w: f32,
    stage_h: f32,
    sel_rect: (f32, f32, f32, f32),
    pop_w: f32,
    pop_h: f32,
) -> (f32, f32) {
    const MARGIN: f32 = 8.0;
    const GAP: f32 = 10.0;
    let (sl, st, sr, sb) = sel_rect;
    let max_left = (stage_w - pop_w - MARGIN).max(MARGIN);
    let max_top = (stage_h - pop_h - MARGIN).max(MARGIN);

    let candidates = [
        // Below selection (preferred for text lines)
        (sl, sb + GAP),
        // Above selection
        (sl, st - pop_h - GAP),
        // Right of selection
        (sr + GAP, st),
        // Left of selection
        (sl - pop_w - GAP, st),
    ];

    let overflow = |(left, top): (f32, f32)| -> f32 {
        (MARGIN - left).max(0.0)
            + (MARGIN - top).max(0.0)
            + (left + pop_w - (stage_w - MARGIN)).max(0.0)
            + (top + pop_h - (stage_h - MARGIN)).max(0.0)
    };

    let mut best = candidates[0];
    let mut best_score = overflow(best);
    for cand in &candidates[1..] {
        let score = overflow(*cand);
        if score + 0.5 < best_score {
            best = *cand;
            best_score = score;
        }
    }

    (
        best.0.clamp(MARGIN, max_left),
        best.1.clamp(MARGIN, max_top),
    )
}

fn status(label: &'static str, cx: &App) -> Div {
    col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_2()
        .p_3()
        .child(hint(label, cx))
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_ZOOM, MIN_ZOOM, PageTextSelection, TextPos, WHEEL_PIXEL_COOLDOWN,
        WHEEL_PIXEL_RESET_GAP, WheelPager, ZOOM_STEP_FACTOR, ZoomPan, contained_image_rect,
        extract_selected_text, format_media_time, format_playback_rate, hit_test_text,
        point_in_image_normalized, seek_fraction_at, selection_rects, step_index,
        wheel_zoom_factor,
    };
    use crate::file_preview::{PageTextLayer, TextSpan};
    use gpui::{Bounds, ScrollDelta, TouchPhase, point, px, size};
    use std::time::{Duration, Instant};

    #[gpui::test]
    fn markdown_preview_centers_html_heading_and_image_link(cx: &mut gpui::TestAppContext) {
        cx.update(gpui::init);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("README.md");
        std::fs::write(
            dir.path().join("logo.svg"),
            include_bytes!("../../assets/readme/logo.svg"),
        )
        .unwrap();
        std::fs::write(
            &path,
            r#"<h1 align="center"><u>yi-code</u></h1>

<p align="center"><a href="https://yicode.dev"><img src="logo.svg" width="20" height="20">Docs</a></p>

<p><u>Body</u></p>"#,
        )
        .unwrap();
        let (_, cx) = cx.add_window_view(|_, cx| super::FilePreview::new(path.into(), None, cx));
        cx.run_until_parked();
        cx.refresh().unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scale = window.scale_factor();
            let center = f32::from(window.viewport_size().width) / 2.;
            let mut lines = window.painted_underlines();
            lines.sort_by_key(|line| line.bounds.origin.y.0 as i32);
            assert_eq!(lines.len(), 3, "{lines:?}");
            // Only the link text is underlined. Its center is half an icon to the right.
            let line_center = |i: usize| {
                let bounds = lines[i].bounds;
                (bounds.origin.x.0 + bounds.size.width.0 / 2.) / scale
            };
            assert!((line_center(0) - center).abs() < 1., "{lines:?}");
            assert!((line_center(1) - center - 10.).abs() < 1., "{lines:?}");
            assert!(line_center(2) < center / 2.);
        });
    }

    #[test]
    fn zoom_pan_anchors_cursor_clamps_bounds_and_maps_wheel() {
        let container = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(300.)));
        let mut zp = ZoomPan::default();
        assert_eq!(zp.percent(), 100);
        assert!(!zp.is_zoomed());

        // Zooming 2x at cursor (300, 150) — 100px right of center — keeps that image point stationary.
        let cursor = point(px(300.), px(150.));
        assert!(zp.zoom_at(2.0, Some(cursor), container, 400.0, 300.0));
        assert_eq!(zp.percent(), 200);
        // dx = +100, ratio = 2 => pan_x = 100 - 100*2 = -100, clamped within [-200, 200].
        assert!((zp.pan.0 - (-100.0)).abs() < 0.01);
        assert!(zp.pan.1.abs() < 0.01);

        // Rect reflects scaled size and panned origin.
        let rect = zp
            .rect_for_base(container, 400.0, 300.0)
            .expect("zoomed rect");
        assert!((f32::from(rect.size.width) - 800.0).abs() < 0.01);
        assert!((f32::from(rect.origin.x) - (-300.0)).abs() < 0.01);

        // Pan clamps at edges so image never leaves viewport.
        assert!(zp.set_pan_clamped((999.0, -999.0), container, 400.0, 300.0));
        assert!((zp.pan.0 - 200.0).abs() < 0.01);
        assert!((zp.pan.1 - (-150.0)).abs() < 0.01);

        // Scale clamps to [MIN_ZOOM, MAX_ZOOM] and snaps near 100%.
        assert!(zp.zoom_at(100.0, None, container, 400.0, 300.0));
        assert!((zp.scale - MAX_ZOOM).abs() < 1e-4);
        assert!(!zp.can_zoom_in());

        assert!(zp.zoom_at(0.001, None, container, 400.0, 300.0));
        assert!((zp.scale - MIN_ZOOM).abs() < 1e-4);
        assert!(!zp.can_zoom_out());
        assert_eq!(zp.pan, (0.0, 0.0));

        // Wheel direction: scroll up = zoom in, scroll down = zoom out.
        assert_eq!(
            wheel_zoom_factor(ScrollDelta::Lines(point(0.0, 3.0))),
            Some(ZOOM_STEP_FACTOR)
        );
        assert_eq!(
            wheel_zoom_factor(ScrollDelta::Lines(point(0.0, -3.0))),
            Some(1.0 / ZOOM_STEP_FACTOR)
        );
        let px_in = wheel_zoom_factor(ScrollDelta::Pixels(point(px(0.), px(50.)))).unwrap();
        let px_out = wheel_zoom_factor(ScrollDelta::Pixels(point(px(0.), px(-50.)))).unwrap();
        assert!(px_in > 1.0 && px_out < 1.0);
    }

    #[test]
    fn contained_image_rect_centers_landscape_and_portrait_images() {
        let container = Bounds::new(point(px(10.), px(20.)), size(px(400.), px(200.)));
        // Portrait image (100x200) fits height = 200, width = 100, centered horizontally.
        let portrait = contained_image_rect(container, 100.0, 200.0).expect("portrait rect");
        assert!((f32::from(portrait.origin.x) - 160.0).abs() < 0.01);
        assert!((f32::from(portrait.origin.y) - 20.0).abs() < 0.01);
        assert!((f32::from(portrait.size.width) - 100.0).abs() < 0.01);
        assert!((f32::from(portrait.size.height) - 200.0).abs() < 0.01);

        // Ultra-wide image (800x100) fits width = 400, height = 50, centered vertically.
        let wide = contained_image_rect(container, 800.0, 100.0).expect("wide rect");
        assert!((f32::from(wide.origin.x) - 10.0).abs() < 0.01);
        assert!((f32::from(wide.origin.y) - 95.0).abs() < 0.01);
        assert!((f32::from(wide.size.width) - 400.0).abs() < 0.01);
        assert!((f32::from(wide.size.height) - 50.0).abs() < 0.01);

        // Normalization respects clamp flag.
        assert_eq!(
            point_in_image_normalized(portrait, point(px(50.), px(120.)), false),
            None
        );
        assert_eq!(
            point_in_image_normalized(portrait, point(px(50.), px(120.)), true),
            Some((0.0, 0.5))
        );
    }

    #[test]
    fn text_selection_hit_tests_highlights_and_extracts_cjk_and_table_spans() {
        let layer = PageTextLayer {
            spans: vec![
                TextSpan {
                    text: "季度".into(),
                    left: 0.1,
                    top: 0.1,
                    right: 0.3,
                    bottom: 0.15,
                    break_after: "\t",
                },
                TextSpan {
                    text: "Revenue".into(),
                    left: 0.4,
                    top: 0.1,
                    right: 0.7,
                    bottom: 0.15,
                    break_after: "\n",
                },
                TextSpan {
                    text: "第一季度".into(),
                    left: 0.1,
                    top: 0.2,
                    right: 0.5,
                    bottom: 0.25,
                    break_after: "\n",
                },
            ],
        };

        // Click near midpoint of "季度" hits between '季' and '度'.
        let p0 = hit_test_text(&layer, 0.2, 0.12).expect("hit first span");
        assert_eq!(
            p0,
            TextPos {
                span: 0,
                char_idx: 1
            }
        );

        // Drag to right side of "Revenue" selects "度\tRevenue".
        let p1 = hit_test_text(&layer, 0.85, 0.12).expect("hit second span");
        assert_eq!(
            p1,
            TextPos {
                span: 1,
                char_idx: 7
            }
        );

        let sel = PageTextSelection {
            anchor: p0,
            focus: p1,
        };
        assert_eq!(extract_selected_text(&layer, sel), "度\tRevenue");
        let rects = selection_rects(&layer, sel);
        assert_eq!(rects.len(), 2);
        assert!((rects[0].0 - 0.2).abs() < 0.01 && (rects[0].2 - 0.3).abs() < 0.01);
        assert!((rects[1].0 - 0.4).abs() < 0.01 && (rects[1].2 - 0.7).abs() < 0.01);

        // Backward drag across rows preserves tab and newline separators.
        let backward = PageTextSelection {
            anchor: TextPos {
                span: 2,
                char_idx: 2,
            },
            focus: TextPos {
                span: 0,
                char_idx: 0,
            },
        };
        assert_eq!(
            extract_selected_text(&layer, backward),
            "季度\tRevenue\n第一"
        );
        assert_eq!(selection_rects(&layer, backward).len(), 3);
    }

    #[test]
    fn formats_media_time_rate_and_seek_fraction() {
        assert_eq!(format_media_time(Duration::from_secs(0)), "00:00");
        assert_eq!(format_media_time(Duration::from_secs(75)), "01:15");
        assert_eq!(format_media_time(Duration::from_secs(3665)), "1:01:05");
        assert_eq!(format_playback_rate(1.0), "1×");
        assert_eq!(format_playback_rate(1.25), "1.25×");
        assert_eq!(format_playback_rate(1.5), "1.5×");
        assert_eq!(format_playback_rate(2.0), "2×");

        let bounds = Bounds::new(point(px(10.), px(0.)), size(px(200.), px(4.)));
        assert_eq!(seek_fraction_at(bounds, px(10.)), Some(0.0));
        assert_eq!(seek_fraction_at(bounds, px(110.)), Some(0.5));
        assert_eq!(seek_fraction_at(bounds, px(250.)), Some(1.0));
        assert_eq!(seek_fraction_at(bounds, px(0.)), Some(0.0));
        assert_eq!(seek_fraction_at(Bounds::default(), px(50.)), None);
    }

    #[test]
    fn step_index_respects_page_bounds() {
        assert_eq!(step_index(0, 1, 1), None);
        assert_eq!(step_index(0, 3, -1), None);
        assert_eq!(step_index(0, 3, 1), Some(1));
        assert_eq!(step_index(1, 3, -1), Some(0));
        assert_eq!(step_index(1, 3, 1), Some(2));
        assert_eq!(step_index(2, 3, 1), None);
    }

    #[test]
    fn wheel_pager_turns_pages_for_mouse_lines_and_touchpad_pixels() {
        let mut pager = WheelPager::default();
        let t0 = Instant::now();

        // Standard mouse wheel: negative Y = wheel down = next page, positive Y = prev page.
        assert_eq!(
            pager.feed(ScrollDelta::Lines(point(0.0, -3.0)), TouchPhase::Moved, t0),
            1
        );
        assert_eq!(
            pager.feed(ScrollDelta::Lines(point(0.0, 3.0)), TouchPhase::Moved, t0),
            -1
        );

        // Touchpad pixel stream accumulates to threshold then cools down briefly.
        assert_eq!(
            pager.feed(
                ScrollDelta::Pixels(point(px(0.), px(-20.))),
                TouchPhase::Moved,
                t0
            ),
            0
        );
        assert_eq!(
            pager.feed(
                ScrollDelta::Pixels(point(px(0.), px(-25.))),
                TouchPhase::Moved,
                t0 + Duration::from_millis(16)
            ),
            1
        );
        // Immediate inertial tail inside cooldown is ignored.
        assert_eq!(
            pager.feed(
                ScrollDelta::Pixels(point(px(0.), px(-60.))),
                TouchPhase::Moved,
                t0 + Duration::from_millis(50)
            ),
            0
        );
        // After cooldown + reset gap, scrolling up turns to previous page.
        let t1 = t0 + WHEEL_PIXEL_COOLDOWN + WHEEL_PIXEL_RESET_GAP;
        assert_eq!(
            pager.feed(
                ScrollDelta::Pixels(point(px(0.), px(45.))),
                TouchPhase::Moved,
                t1
            ),
            -1
        );
    }

    #[test]
    fn office_annotation_context_formats_location_and_multiline_quote() {
        use super::{
            OfficeAnnotationLocation, build_office_annotation_context, compact_selection_excerpt,
        };
        use std::path::Path;

        let path = Path::new(r"D:\docs\需求方案.docx");
        let loc = OfficeAnnotationLocation {
            badge: "Word · 第 2 页".into(),
            location: "第 2 页 / 共 5 页".into(),
            summary: "需求方案.docx · 第 2 页".into(),
        };
        let ctx = build_office_annotation_context(path, &loc, "第一行内容\n\n第二行内容");
        assert_eq!(ctx.label, "Document Annotation");
        assert_eq!(ctx.summary, "需求方案.docx · 第 2 页");
        assert!(
            ctx.content
                .contains("Document Annotation: \"需求方案.docx\"")
        );
        assert!(ctx.content.contains("Location: 第 2 页 / 共 5 页"));
        assert!(
            ctx.content
                .contains("Selected text:\n> 第一行内容\n>\n> 第二行内容"),
            "unexpected content:\n{}",
            ctx.content
        );

        assert_eq!(
            compact_selection_excerpt("  第一行\n  第二行  ", 20),
            "第一行 第二行"
        );
        assert_eq!(compact_selection_excerpt("一二三四五六", 4), "一二三四…");
    }

    #[test]
    fn crop_office_selection_png_converts_bgra_crops_with_padding_and_highlights() {
        use super::crop_office_selection_png;
        use gpui::RenderImage;
        use image::{Frame, Rgba, RgbaImage};

        // Create a 400x300 BGRA RenderImage filled with solid RGB(240, 200, 100) => BGRA(100, 200, 240, 255).
        let mut bgra = RgbaImage::new(400, 300);
        for p in bgra.pixels_mut() {
            *p = Rgba([100, 200, 240, 255]);
        }
        let render_img = RenderImage::new([Frame::new(bgra)]);

        // Empty rects returns None.
        assert!(crop_office_selection_png(&render_img, &[], [100, 100, 255, 80]).is_none());

        // Select a center region [0.4..0.6] x [0.4..0.5] => pixels (160..240, 120..150).
        let png = crop_office_selection_png(&render_img, &[(0.4, 0.4, 0.6, 0.5)], [0, 0, 255, 128])
            .expect("cropped png");
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert!(
            decoded.width() >= 240 && decoded.width() <= 400,
            "width={}",
            decoded.width()
        );
        assert!(
            decoded.height() >= 100 && decoded.height() <= 300,
            "height={}",
            decoded.height()
        );
        // Corner pixel outside the highlighted text rect should keep original RGBA(240, 200, 100, 255).
        assert_eq!(*decoded.get_pixel(0, 0), Rgba([240, 200, 100, 255]));
        // Center pixel inside the highlighted text rect should be blended toward blue (R drops, B rises).
        let mid = *decoded.get_pixel(decoded.width() / 2, decoded.height() / 2);
        assert!(mid[0] < 160 && mid[2] > 160, "mid pixel = {mid:?}");
    }

    #[test]
    fn annotation_popover_positions_below_above_and_clamps_inside_stage() {
        use super::compute_annotation_popover_position;

        // Selection near top-left: fits below selection.
        let (x, y) = compute_annotation_popover_position(
            500.0,
            600.0,
            (40.0, 50.0, 200.0, 80.0),
            300.0,
            100.0,
        );
        assert!((x - 40.0).abs() < 0.01);
        assert!((y - 90.0).abs() < 0.01);

        // Selection near bottom: flips above selection.
        let (x, y) = compute_annotation_popover_position(
            500.0,
            600.0,
            (40.0, 520.0, 200.0, 550.0),
            300.0,
            100.0,
        );
        assert!((x - 40.0).abs() < 0.01);
        assert!((y - 410.0).abs() < 0.01);

        // Full-page selection (Ctrl+A): clamped cleanly inside stage bounds.
        let (x, y) = compute_annotation_popover_position(
            360.0,
            400.0,
            (0.0, 0.0, 360.0, 400.0),
            320.0,
            100.0,
        );
        assert!(x >= 8.0 && x + 320.0 <= 352.0);
        assert!(y >= 8.0 && y + 100.0 <= 392.0);
    }
}
