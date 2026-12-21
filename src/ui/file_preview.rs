use super::*;
use crate::file_preview::{
    self, Content, OfficePreview, PageTextLayer, PdfPreview, PresentationPreview,
    SpreadsheetPreview, TextSpan, VideoPreview, WordPreview,
};
use gpui::{
    assets::IconName as Asset,
    component::{
        clipboard::Clipboard,
        input::{Editor, EditorState, InputEvent, Position},
        text::{TextView, TextViewState, TextViewStyle},
    },
};
use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};
use url::Url;

const WHEEL_PIXEL_THRESHOLD: f32 = 40.0;
const WHEEL_PIXEL_COOLDOWN: Duration = Duration::from_millis(160);
const WHEEL_PIXEL_RESET_GAP: Duration = Duration::from_millis(320);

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
    show_markdown_source: bool,
    show_office_text: bool,
    line: Option<u32>,
    task: Option<Task<()>>,
    loading: bool,
    wheel_pager: WheelPager,
    video_frame: Option<Arc<RenderImage>>,
    video_task: Option<Task<()>>,
    seek_bounds: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    page_bounds: Rc<Cell<Bounds<Pixels>>>,
    text_selection: Option<PageTextSelection>,
    zoom: ZoomPan,
    pan_drag: Option<(MouseButton, Point<Pixels>, (f32, f32))>,
}

pub(super) struct OpenPreview(pub PathBuf);

impl EventEmitter<OpenPreview> for FilePreview {}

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
            show_markdown_source: line.is_some(),
            show_office_text: false,
            line,
            task: None,
            loading: false,
            wheel_pager: WheelPager::default(),
            video_frame: None,
            video_task: None,
            seek_bounds: Rc::new(Cell::new(Bounds::default())),
            focus: cx.focus_handle(),
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            page_bounds: Rc::new(Cell::new(Bounds::default())),
            text_selection: None,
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
            .unwrap_or_else(|| "文件".into());
        self.saving = true;
        self.save_error = None;
        let saved_snapshot = text.clone();
        let write = cx
            .background_executor()
            .spawn(async move { file_preview::write_text(&path, &text, format) });
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |view, cx| {
                view.saving = false;
                match result {
                    Ok(()) => {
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
                            format!("已保存 {file_name}"),
                            cx,
                        );
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        view.save_error = Some(msg.clone());
                        super::notices::push_global_notice(
                            super::notices::NoticeLevel::Error,
                            format!("保存 {file_name} 失败：{msg}"),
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
                .tooltip("放弃修改并重新加载")
                .accessibility_label("放弃修改并重新加载")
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
                .label(if saving { "保存中…" } else { "保存" })
                .tooltip("保存文件 (Ctrl+S)")
                .accessibility_label("保存文件")
                .on_click(move |_, _, cx| {
                    save_preview.update(cx, |view, cx| view.save(cx));
                }),
        ]
    }

    pub(super) fn view_mode_button(preview: &Entity<Self>, cx: &App) -> Option<Button> {
        let view = preview.read(cx);
        if view.is_markdown() {
            let (label, tooltip) = if view.show_markdown_source {
                ("预览", "显示 Markdown 预览")
            } else {
                ("源码", "编辑 Markdown 源码")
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
                ("排版", "切换回原版排版预览")
            } else {
                ("文本", "切换到可自由选择的文本视图")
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
                            view.text_selection = None;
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
                    .label("浏览器预览")
                    .tooltip("在右侧栏浏览器中预览此 HTML 文件")
                    .accessibility_label("在右侧栏浏览器中预览")
                    .on_click(move |_, window, cx| {
                        browser_pane::open_file_in_global_browser(&path, window, cx);
                    }),
            );
        }
        None
    }

    fn markdown(&self, state: &Entity<TextViewState>, cx: &Context<Self>) -> impl IntoElement {
        let base_url = Url::from_file_path(dunce::simplified(&self.path)).ok();
        let image_base = base_url.clone();
        let preview = cx.weak_entity();
        div()
            .id("markdown-preview")
            .role(Role::Document)
            .aria_label("Markdown 预览")
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .px(px(SIDE_PANEL_INSET))
            .child(super::appearance::markdown_accent(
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
                            .tooltip("复制代码")
                            .accessibility_label("复制代码")
                    })
                    .image_source(move |source| {
                        let url = Url::options()
                            .base_url(image_base.as_ref())
                            .parse(source)
                            .ok();
                        if let Some(url) = url {
                            match url.scheme() {
                                "file" => {
                                    if let Ok(path) = url.to_file_path() {
                                        return ImageSource::from(path);
                                    }
                                }
                                "http" | "https" => return ImageSource::from(url.to_string()),
                                _ => {}
                            }
                        }
                        ImageSource::from(|_: &mut Window, _: &mut App| None)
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
                                    let _ = preview.update(cx, |_, cx| cx.emit(OpenPreview(path)));
                                }
                            }
                            _ => {}
                        }
                    }),
                cx,
            ))
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.wheel_pager.reset();
        self.zoom.reset();
        self.pan_drag = None;
        self.stop_video_loop(cx);
        let path = self.path.clone();
        self.load(move || file_preview::read(&path), cx);
    }

    pub(super) fn pause_media(&mut self, cx: &mut Context<Self>) {
        if let Some(Ok(Content::Video(video))) = &self.content {
            video.pause();
            cx.notify();
        }
    }

    fn stop_video_loop(&mut self, cx: &mut Context<Self>) {
        self.video_task = None;
        if let Some(old) = self.video_frame.take() {
            cx.drop_image(old, None);
        }
    }

    fn start_video_loop(&mut self, video: &VideoPreview, cx: &mut Context<Self>) {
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
                    match futures_util::future::select(recv, tick).await {
                        futures_util::future::Either::Left((Err(_), _)) => break,
                        _ => {}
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
                let video = match &content {
                    Ok(Content::Video(video)) => Some(video.clone()),
                    _ => None,
                };
                view.content = Some(content);
                view.loading = false;
                view.editor = None;
                view.editor_sub = None;
                view.saved_text.clear();
                view.dirty = false;
                view.saving = false;
                view.save_task = None;
                view.save_error = None;
                view.markdown = None;
                view.office_markdown = None;
                view.text_selection = None;
                view.zoom.pan = (0.0, 0.0);
                view.pan_drag = None;
                view.page_bounds.set(Bounds::default());
                if let Some(video) = video {
                    view.start_video_loop(&video, cx);
                } else {
                    view.stop_video_loop(cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn current_office_text_layer(&self) -> Option<&Arc<PageTextLayer>> {
        match &self.content {
            Some(Ok(Content::Office(office))) => office.text_layer(),
            _ => None,
        }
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

    fn copy_selected_office_text(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.selected_office_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        super::notices::push_global_notice(
            super::notices::NoticeLevel::Success,
            "已复制选中文本",
            cx,
        );
        true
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
        _: &mut Window,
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
                cx.stop_propagation();
            }
        } else if k.key == "escape" {
            if self.text_selection.take().is_some() {
                cx.notify();
                cx.stop_propagation();
            } else if self.reset_zoom(cx) {
                cx.stop_propagation();
            }
        }
    }

    fn zoom_controls(&self, selectable: bool, cx: &Context<Self>) -> Div {
        let reset_tip = if selectable {
            "重置缩放 (Ctrl+0) · 放大后按住右键/中键或 Alt+左键拖动"
        } else {
            "重置缩放 (Ctrl+0) · 放大后可拖拽平移，双击快速缩放"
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
                    .tooltip("缩小 (Ctrl+- / Ctrl+滚轮)")
                    .accessibility_label("缩小")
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
                    .accessibility_label("重置缩放")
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
                    .tooltip("放大 (Ctrl++ / Ctrl+滚轮)")
                    .accessibility_label("放大")
                    .disabled(!self.zoom.can_zoom_in())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.apply_zoom(ZOOM_STEP_FACTOR, None, cx);
                    })),
            )
    }

    fn image_toolbar(&self, image: &Arc<RenderImage>, cx: &Context<Self>) -> Div {
        let sz = image.size(0);
        let dims = format!("{} × {}", sz.width.0.max(0), sz.height.0.max(0));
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
    }

    fn copy_selection_button(&self, cx: &Context<Self>) -> Option<Button> {
        self.selected_office_text()?;
        Some(
            Button::new("office-copy-selection")
                .ghost()
                .xsmall()
                .h(px(24.))
                .px_2()
                .rounded(px(6.))
                .icon(Asset::Copy)
                .label("复制选中")
                .tooltip("复制选中文本 (Ctrl+C)")
                .accessibility_label("复制选中文本")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.copy_selected_office_text(cx);
                })),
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
                    let Some((nx, ny)) = point_in_image_normalized(rect, event.position, false)
                    else {
                        if view.text_selection.take().is_some() {
                            cx.notify();
                        }
                        return;
                    };
                    if event.click_count >= 3 {
                        view.select_all_office_text(cx);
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
                    } else {
                        view.text_selection = Some(PageTextSelection {
                            anchor: pos,
                            focus: pos,
                        });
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
            .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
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
                if !selectable || event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let Some(mut sel) = view.text_selection else {
                    return;
                };
                let rect = view.page_bounds.get();
                let Some((nx, ny)) = point_in_image_normalized(rect, event.position, true) else {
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
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    if view.pan_drag.take().is_some() {
                        cx.notify();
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
        prev_label: &'static str,
        next_label: &'static str,
        has_prev: bool,
        has_next: bool,
        on_prev: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        on_next: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        selectable: bool,
        extra: Option<Button>,
        cx: &Context<Self>,
    ) -> Div {
        let prev_btn = Button::new(SharedString::from(format!("{id_prefix}-previous")))
            .ghost()
            .small()
            .icon(IconName::ChevronLeft)
            .tooltip(prev_label)
            .accessibility_label(prev_label)
            .disabled(self.loading || !has_prev)
            .on_click(cx.listener(move |view, _, _, cx| on_prev(view, cx)));
        let next_btn = Button::new(SharedString::from(format!("{id_prefix}-next")))
            .ghost()
            .small()
            .icon(IconName::ChevronRight)
            .tooltip(next_label)
            .accessibility_label(next_label)
            .disabled(self.loading || !has_next)
            .on_click(cx.listener(move |view, _, _, cx| on_next(view, cx)));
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
            .children(extra)
    }

    fn pdf_pager(&self, pdf: &PdfPreview, cx: &Context<Self>) -> Div {
        let prev = pdf.index.checked_sub(1);
        let next = (pdf.index + 1 < pdf.count).then_some(pdf.index + 1);
        let pdf_prev = pdf.clone();
        let pdf_next = pdf.clone();
        self.page_controls(
            "pdf",
            format!("第 {} 页，共 {} 页", pdf.index + 1, pdf.count),
            "上一页",
            "下一页",
            prev.is_some(),
            next.is_some(),
            move |view, cx| {
                if let Some(index) = prev {
                    let pdf = pdf_prev.clone();
                    view.load(move || pdf.page(index).map(Content::Pdf), cx);
                }
            },
            move |view, cx| {
                if let Some(index) = next {
                    let pdf = pdf_next.clone();
                    view.load(move || pdf.page(index).map(Content::Pdf), cx);
                }
            },
            false,
            None,
            cx,
        )
    }

    fn word_pager(&self, word: &WordPreview, cx: &Context<Self>) -> Div {
        let prev = word.pdf.index.checked_sub(1);
        let next = (word.pdf.index + 1 < word.pdf.count).then_some(word.pdf.index + 1);
        let word_prev = word.clone();
        let word_next = word.clone();
        self.page_controls(
            "word",
            format!("第 {} 页，共 {} 页", word.pdf.index + 1, word.pdf.count),
            "上一页",
            "下一页",
            prev.is_some(),
            next.is_some(),
            move |view, cx| {
                if let Some(index) = prev {
                    let word = word_prev.clone();
                    view.load(
                        move || {
                            word.page(index)
                                .map(|w| Content::Office(OfficePreview::Word(w)))
                        },
                        cx,
                    );
                }
            },
            move |view, cx| {
                if let Some(index) = next {
                    let word = word_next.clone();
                    view.load(
                        move || {
                            word.page(index)
                                .map(|w| Content::Office(OfficePreview::Word(w)))
                        },
                        cx,
                    );
                }
            },
            true,
            self.copy_selection_button(cx),
            cx,
        )
    }

    fn presentation_pager(&self, deck: &PresentationPreview, cx: &Context<Self>) -> Div {
        let prev = deck.index.checked_sub(1);
        let next = (deck.index + 1 < deck.count).then_some(deck.index + 1);
        let deck_prev = deck.clone();
        let deck_next = deck.clone();
        self.page_controls(
            "pptx",
            format!("第 {} 张，共 {} 张", deck.index + 1, deck.count),
            "上一张",
            "下一张",
            prev.is_some(),
            next.is_some(),
            move |view, cx| {
                if let Some(index) = prev {
                    let deck = deck_prev.clone();
                    view.load(
                        move || {
                            deck.slide(index)
                                .map(|d| Content::Office(OfficePreview::Presentation(d)))
                        },
                        cx,
                    );
                }
            },
            move |view, cx| {
                if let Some(index) = next {
                    let deck = deck_next.clone();
                    view.load(
                        move || {
                            deck.slide(index)
                                .map(|d| Content::Office(OfficePreview::Presentation(d)))
                        },
                        cx,
                    );
                }
            },
            true,
            self.copy_selection_button(cx),
            cx,
        )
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
            .children(self.copy_selection_button(cx))
    }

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
            .aria_label("视频预览")
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .m_3()
            .rounded(px(10.))
            .bg(hsla(0., 0., 0.05, 1.))
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .cursor_pointer()
            .on_click(move |_, _, _| video_canvas_click.toggle_play())
            .when_some(self.video_frame.as_ref(), |d, frame| {
                d.child(img(frame.clone()).absolute().inset_0().size_full())
            })
            .when(self.video_frame.is_none(), |d| {
                d.flex()
                    .items_center()
                    .justify_center()
                    .child(hint("正在加载画面…", cx))
            })
            .when(!snapshot.playing, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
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
                                "暂停"
                            } else if snapshot.ended {
                                "重播"
                            } else {
                                "播放"
                            })
                            .accessibility_label(if snapshot.playing {
                                "暂停"
                            } else if snapshot.ended {
                                "重播"
                            } else {
                                "播放"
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
                            .tooltip("切换倍速")
                            .accessibility_label("切换倍速")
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
                                "关闭循环播放"
                            } else {
                                "开启循环播放"
                            })
                            .accessibility_label("切换循环播放")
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
                                "取消静音"
                            } else {
                                "静音"
                            })
                            .accessibility_label(if snapshot.muted {
                                "取消静音"
                            } else {
                                "静音"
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
        let content = col().flex_1().min_h_0().min_w_0().overflow_hidden();
        match &self.content {
            None => content.child(status("正在读取文件…", cx)),
            Some(Err(error)) => content.child(div().p_3().child(error_message(
                "file-preview-error",
                error,
                cx,
            ))),
            Some(Ok(Content::Info { size, extension })) => {
                let file_type = if extension.is_empty() {
                    "无扩展名".to_owned()
                } else {
                    format!(".{extension}")
                };
                content.child(
                    status("文件信息", cx).child(hint(format!("{file_type} · {size} 字节"), cx)),
                )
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
                        content.child(status("空文件", cx))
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
                                    cx.notify();
                                }
                            }
                        });
                        self.editor = Some(editor);
                        self.editor_sub = Some(sub);
                    }
                    let editor = self.editor.as_ref().expect("editor initialized").clone();
                    if let Some(line) = self.line.take() {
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
                                .aria_label("文件内容")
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
                    .when(is_truncated, |d| {
                        d.child(
                            div()
                                .px_3()
                                .py_2()
                                .child(hint("文件超过 1 MiB，仅只读预览前部内容", cx)),
                        )
                    })
            }
            Some(Ok(Content::Image(image))) => content
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::handle_image_key_down))
                .on_scroll(cx.listener(Self::handle_preview_wheel))
                .child(self.zoomable_image("图片预览", image, None, false, cx))
                .child(self.image_toolbar(image, cx)),
            Some(Ok(Content::Pdf(pdf))) => content
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::handle_image_key_down))
                .on_scroll(cx.listener(Self::handle_preview_wheel))
                .child(self.zoomable_image("PDF 页面", &pdf.image, None, false, cx))
                .child(self.pdf_pager(pdf, cx)),
            Some(Ok(Content::Office(office))) if self.show_office_text => {
                let md = office.markdown().to_owned();
                if md.trim().is_empty() {
                    content.child(status("未提取到可显示的文本内容", cx))
                } else {
                    let state = self
                        .office_markdown
                        .get_or_insert_with(|| cx.new(|cx| TextViewState::markdown(&md, cx)))
                        .clone();
                    content.child(self.markdown(&state, cx))
                }
            }
            Some(Ok(Content::Office(OfficePreview::Word(word)))) => content
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::handle_office_key_down))
                .on_scroll(cx.listener(Self::handle_preview_wheel))
                .child(self.zoomable_image(
                    "Word 页面",
                    &word.pdf.image,
                    word.text_layer(),
                    true,
                    cx,
                ))
                .child(self.word_pager(word, cx)),
            Some(Ok(Content::Office(OfficePreview::Presentation(deck)))) => content
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::handle_office_key_down))
                .on_scroll(cx.listener(Self::handle_preview_wheel))
                .child(self.zoomable_image("幻灯片", &deck.image, Some(&deck.text_layer), true, cx))
                .child(self.presentation_pager(deck, cx)),
            Some(Ok(Content::Office(OfficePreview::Spreadsheet(sheet)))) => {
                let body = match &sheet.image {
                    Some(image) => {
                        self.zoomable_image("工作表", image, Some(&sheet.text_layer), true, cx)
                    }
                    None => status("此工作表为空", cx).id("xlsx-empty-sheet"),
                }
                .on_scroll(cx.listener(Self::handle_preview_wheel));
                content
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::handle_office_key_down))
                    .child(body)
                    .when(sheet.truncated, |d| {
                        d.child(div().px_3().py_1().child(hint(
                            "表格较大，仅预览前部区域；完整内容请用默认应用打开",
                            cx,
                        )))
                    })
                    .child(self.spreadsheet_tabs(sheet, cx))
            }
            Some(Ok(Content::Video(video))) => self.render_video(video, cx),
        }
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
    for span_idx in start.span..=last_span {
        let span = &layer.spans[span_idx];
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
    for span_idx in start.span..=last_span {
        let span = &layer.spans[span_idx];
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

fn seek_fraction_at(bounds: Bounds<Pixels>, x: Pixels) -> Option<f64> {
    let width = f32::from(bounds.size.width);
    if width <= 1.0 {
        return None;
    }
    let rel = (f32::from(x) - f32::from(bounds.left())) / width;
    Some(f64::from(rel.clamp(0.0, 1.0)))
}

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
}
