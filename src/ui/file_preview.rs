use super::*;
use crate::file_preview::{self, Content, PdfPreview};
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
                TextView::new(state)
                    .markdown_extensions(super::math::extensions())
                    .min_w_0()
                    .overflow_hidden()
                    .py_3()
                    .scrollable(true)
                    .selectable(true)
                    .style(
                        TextViewStyle::default()
                            .table(StyleRefinement::default().bg(cx.theme().secondary)),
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

    fn pdf_pager(&self, pdf: &PdfPreview, cx: &Context<Self>) -> Div {
        let page_button = |id, label, icon, index: Option<u32>| {
            let pdf = pdf.clone();
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .tooltip(label)
                .accessibility_label(label)
                .disabled(self.loading || index.is_none())
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(index) = index {
                        let pdf = pdf.clone();
                        view.load(move || pdf.page(index).map(Content::Pdf), cx);
                    }
                }))
        };
        row()
            .justify_center()
            .flex_shrink_0()
            .gap_2()
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(page_button(
                "pdf-previous",
                "上一页",
                IconName::ChevronLeft,
                pdf.index.checked_sub(1),
            ))
            .child(hint(
                format!("第 {} 页，共 {} 页", pdf.index + 1, pdf.count),
                cx,
            ))
            .child(page_button(
                "pdf-next",
                "下一页",
                IconName::ChevronRight,
                (pdf.index + 1 < pdf.count).then_some(pdf.index + 1),
            ))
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
                                .soft_wrap(true)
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
                .child(self.pdf_pager(pdf, cx)),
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
