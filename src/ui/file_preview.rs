use super::*;
use crate::file_preview::{
    self, Content, OfficePreview, PdfPreview, PresentationPreview, SpreadsheetPreview,
};
use gpui::component::{
    clipboard::Clipboard,
    input::{Editor, EditorState, Position},
    text::{TextView, TextViewState, TextViewStyle},
};
use std::path::Path;
use url::Url;

pub(super) struct FilePreview {
    pub(super) path: Arc<Path>,
    content: Option<Result<Content, String>>,
    editor: Option<Entity<EditorState>>,
    markdown: Option<Entity<TextViewState>>,
    show_markdown_source: bool,
    line: Option<u32>,
    task: Option<Task<()>>,
    loading: bool,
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
        let path = self.path.clone();
        self.load(move || file_preview::read(&path), cx);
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
                view.content = Some(content);
                view.loading = false;
                view.editor = None;
                view.markdown = None;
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
                .child(preview_image("PDF 页面", &pdf.image))
                .child(self.pdf_pager(pdf, false, cx)),
            Some(Ok(Content::Office(OfficePreview::Word(pdf)))) => content
                .child(preview_image("Word 页面", &pdf.image))
                .child(self.pdf_pager(pdf, true, cx)),
            Some(Ok(Content::Office(OfficePreview::Presentation(deck)))) => content
                .child(preview_image("幻灯片", &deck.image))
                .child(self.presentation_pager(deck, cx)),
            Some(Ok(Content::Office(OfficePreview::Spreadsheet(sheet)))) => {
                let body = match &sheet.image {
                    Some(image) => content.child(preview_image("工作表", image)),
                    None => content.child(status("此工作表为空", cx)),
                };
                body.when(sheet.truncated, |d| {
                    d.child(div().px_3().py_1().child(hint(
                        "表格较大，仅预览前部区域；完整内容请用默认应用打开",
                        cx,
                    )))
                })
                .child(self.spreadsheet_tabs(sheet, cx))
            }
        }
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
