use super::*;
use crate::file_preview::{
    self, Content, OfficePreview, PdfPreview, PresentationPreview, SpreadsheetPreview,
    VideoPreview,
};
use gpui::{
    assets::IconName as Asset,
    component::{
        clipboard::Clipboard,
        input::{Editor, EditorState, Position},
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

#[derive(Default)]
struct WheelPager {
    pixel_accum: f32,
    last_pixel_event: Option<Instant>,
    last_pixel_turn: Option<Instant>,
}

impl WheelPager {
    fn reset(&mut self) {
        self.pixel_accum = 0.0;
        self.last_pixel_event = None;
        self.last_pixel_turn = None;
    }

    fn feed(&mut self, delta: ScrollDelta, touch_phase: TouchPhase, now: Instant) -> isize {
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

pub(super) struct FilePreview {
    pub(super) path: Arc<Path>,
    content: Option<Result<Content, String>>,
    editor: Option<Entity<EditorState>>,
    markdown: Option<Entity<TextViewState>>,
    show_markdown_source: bool,
    line: Option<u32>,
    task: Option<Task<()>>,
    loading: bool,
    wheel_pager: WheelPager,
    video_frame: Option<Arc<RenderImage>>,
    video_task: Option<Task<()>>,
    seek_bounds: Rc<Cell<Bounds<Pixels>>>,
}

pub(super) struct OpenPreview(pub PathBuf);

impl EventEmitter<OpenPreview> for FilePreview {}

impl FilePreview {
    pub(super) fn new(path: Arc<Path>, line: Option<u32>, cx: &mut Context<Self>) -> Self {
        let mut preview = Self {
            path,
            content: None,
            editor: None,
            markdown: None,
            show_markdown_source: line.is_some(),
            line,
            task: None,
            loading: false,
            wheel_pager: WheelPager::default(),
            video_frame: None,
            video_task: None,
            seek_bounds: Rc::new(Cell::new(Bounds::default())),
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

    pub(super) fn markdown_mode_button(preview: &Entity<Self>, cx: &App) -> Option<Button> {
        let view = preview.read(cx);
        if !view.is_markdown() {
            return None;
        }
        let (label, tooltip) = if view.show_markdown_source {
            ("预览", "显示 Markdown 预览")
        } else {
            ("源码", "显示 Markdown 源码")
        };
        let preview = preview.clone();
        Some(
            Button::new("markdown-mode")
                .ghost()
                .small()
                .label(label)
                .tooltip(tooltip)
                .accessibility_label(tooltip)
                .on_click(move |_, _, cx| {
                    preview.update(cx, |view, cx| {
                        view.show_markdown_source = !view.show_markdown_source;
                        cx.notify();
                    });
                }),
        )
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
            .child(
                super::appearance::markdown_accent(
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
                                        let _ =
                                            preview.update(cx, |_, cx| cx.emit(OpenPreview(path)));
                                    }
                                }
                                _ => {}
                            }
                        }),
                    cx,
                ),
            )
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.wheel_pager.reset();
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
            Content::Office(OfficePreview::Word(pdf)) => {
                let Some(next) = step_index(pdf.index as usize, pdf.count as usize, delta) else {
                    return false;
                };
                let pdf = pdf.clone();
                self.load(
                    move || {
                        pdf.page(next as u32)
                            .map(|p| Content::Office(OfficePreview::Word(p)))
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

    fn handle_page_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.modifiers.control {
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
                view.markdown = None;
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
            .flex_shrink_0()
            .gap_2()
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(prev_btn)
            .child(hint(label, cx))
            .child(next_btn)
    }

    fn pdf_pager(&self, pdf: &PdfPreview, is_word: bool, cx: &Context<Self>) -> Div {
        let wrap = move |page: PdfPreview| {
            if is_word {
                Content::Office(OfficePreview::Word(page))
            } else {
                Content::Pdf(page)
            }
        };
        let prev = pdf.index.checked_sub(1);
        let next = (pdf.index + 1 < pdf.count).then_some(pdf.index + 1);
        let pdf_prev = pdf.clone();
        let pdf_next = pdf.clone();
        self.page_controls(
            if is_word { "word" } else { "pdf" },
            format!("第 {} 页，共 {} 页", pdf.index + 1, pdf.count),
            "上一页",
            "下一页",
            prev.is_some(),
            next.is_some(),
            move |view, cx| {
                if let Some(index) = prev {
                    let pdf = pdf_prev.clone();
                    view.load(move || pdf.page(index).map(wrap), cx);
                }
            },
            move |view, cx| {
                if let Some(index) = next {
                    let pdf = pdf_next.clone();
                    view.load(move || pdf.page(index).map(wrap), cx);
                }
            },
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
            cx,
        )
    }

    fn spreadsheet_tabs(&self, sheet: &SpreadsheetPreview, cx: &Context<Self>) -> Stateful<Div> {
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
                    b.bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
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
            .id("xlsx-sheet-tabs")
            .flex_shrink_0()
            .overflow_x_scroll()
            .gap_1()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .children(tabs)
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
                            .icon(
                                Icon::new(Asset::Repeat)
                                    .with_size(px(13.))
                                    .text_color(if snapshot.looping {
                                        theme.ring
                                    } else {
                                        theme.muted_foreground
                                    }),
                            )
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
                            .tooltip(if snapshot.muted { "取消静音" } else { "静音" })
                            .accessibility_label(if snapshot.muted { "取消静音" } else { "静音" })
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
            Some(Ok(Content::Text { text, .. })) if text.is_empty() => {
                content.child(status("空文件", cx))
            }
            Some(Ok(Content::Text { text, truncated })) => {
                let content = if self.is_markdown() && !self.show_markdown_source {
                    let state = self
                        .markdown
                        .get_or_insert_with(|| cx.new(|cx| TextViewState::markdown(text, cx)))
                        .clone();
                    content.child(self.markdown(&state, cx))
                } else {
                    let editor = self.editor.get_or_insert_with(|| {
                        cx.new(|cx| {
                            EditorState::new(window, cx)
                                .language(preview_language(&self.path))
                                .default_value(text.clone())
                                .soft_wrap(false)
                        })
                    });
                    if let Some(line) = self.line.take() {
                        let line = line.min(text.lines().count().saturating_sub(1) as u32);
                        let editor = editor.clone();
                        window.defer(cx, move |window, cx| {
                            editor.update(cx, |editor, cx| {
                                editor.set_cursor_position(Position::new(line, 0), window, cx);
                            });
                        });
                    }
                    content.child(
                        div().flex_1().min_h_0().min_w_0().child(
                            Editor::new(editor)
                                .aria_label("文件内容")
                                .readonly(true)
                                .bordered(false)
                                .appearance(false)
                                .h(relative(1.))
                                .size_full(),
                        ),
                    )
                };
                content.when(*truncated, |d| {
                    d.child(div().px_3().py_2().child(hint("仅预览前 256 KiB", cx)))
                })
            }
            Some(Ok(Content::Image(image))) => content.child(preview_image("图片预览", image)),
            Some(Ok(Content::Pdf(pdf))) => content
                .on_scroll(cx.listener(Self::handle_page_wheel))
                .child(preview_image("PDF 页面", &pdf.image))
                .child(self.pdf_pager(pdf, false, cx)),
            Some(Ok(Content::Office(OfficePreview::Word(pdf)))) => content
                .on_scroll(cx.listener(Self::handle_page_wheel))
                .child(preview_image("Word 页面", &pdf.image))
                .child(self.pdf_pager(pdf, true, cx)),
            Some(Ok(Content::Office(OfficePreview::Presentation(deck)))) => content
                .on_scroll(cx.listener(Self::handle_page_wheel))
                .child(preview_image("幻灯片", &deck.image))
                .child(self.presentation_pager(deck, cx)),
            Some(Ok(Content::Office(OfficePreview::Spreadsheet(sheet)))) => {
                let body = match &sheet.image {
                    Some(image) => preview_image("工作表", image),
                    None => status("此工作表为空", cx).id("xlsx-empty-sheet"),
                }
                .on_scroll(cx.listener(Self::handle_page_wheel));
                content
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
        format!("{rate:.2}×")
            .replace("0×", "×")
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

fn preview_image(label: &'static str, image: &Arc<RenderImage>) -> Stateful<Div> {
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
        .child(img(image.clone()).absolute().inset_0().size_full())
}

#[cfg(test)]
mod tests {
    use super::{
        WHEEL_PIXEL_COOLDOWN, WHEEL_PIXEL_RESET_GAP, WheelPager, format_media_time,
        format_playback_rate, seek_fraction_at, step_index,
    };
    use gpui::{Bounds, ScrollDelta, TouchPhase, point, px, size};
    use std::time::{Duration, Instant};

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
