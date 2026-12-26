use gpui::{
    component::text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin, markdown_ast::Node,
    },
    prelude::*,
    *,
};
use latex_rust::{Dim, MathFont, MathStyle, ParseOptions, SvgOptions, layout, parse_with_options};
use std::sync::LazyLock;

pub(super) fn extensions() -> MarkdownExtensions {
    static EXTENSIONS: LazyLock<MarkdownExtensions> = LazyLock::new(|| {
        super::markdown_image::register(super::diagram::register(
            MarkdownExtensions::default()
                .plugin(InlineMath)
                .block_parser(display_math)
                .block_renderer("display-math", render_display_math),
        ))
    });
    EXTENSIONS.clone()
}

struct Formula {
    svg: String,
    width: f32,
    height: f32,
    baseline: f32,
}

impl Formula {
    fn prepare(latex: &str, style: MathStyle) -> Option<Self> {
        static FONT: LazyLock<Option<MathFont>> = LazyLock::new(|| MathFont::stix_two_math().ok());
        let latex = latex.trim();
        if latex.is_empty() || latex.len() > 8192 {
            return None;
        }
        let font = FONT.as_ref()?;
        let (parsed, _) =
            parse_with_options(latex, &ParseOptions::new().with_max_depth(24)).ok()?;
        let layout = layout(&parsed, font, style).ok()?;
        let width = em(&layout.width);
        let height = em(&(&layout.height + &layout.depth));
        if !width.is_finite() || !height.is_finite() || width <= 0. || height <= 0. {
            return None;
        }
        Some(Self {
            svg: latex_rust::render_svg(&layout, font, &SvgOptions::new()).ok()?,
            width,
            height,
            baseline: em(&layout.height),
        })
    }
}

fn em(value: &Dim) -> f32 {
    f32::from_bits(value.to_ieee32_bits())
}

struct InlineMath;

impl MarkdownPlugin for InlineMath {
    fn name(&self) -> &str {
        "inline-math"
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::InlineMath(math) = node else {
            return None;
        };
        let source = cx.node_source(node)?;
        let style = if source.starts_with("$$") {
            MathStyle::Display
        } else {
            let end = node.position()?.end.offset;
            let body = source.strip_prefix('$')?.strip_suffix('$')?;
            // Use Pandoc's dollar rules so currency such as "$5 and $10" stays prose.
            if body.trim() != body
                || cx
                    .source()
                    .as_bytes()
                    .get(end)
                    .is_some_and(u8::is_ascii_digit)
            {
                return None;
            }
            MathStyle::Text
        };
        Some(
            MarkdownNode::new(self.name(), Formula::prepare(&math.value, style)?)
                .text(source.to_owned()),
        )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        _: &mut App,
    ) -> Option<InlineElement> {
        let formula = node.data::<Formula>()?;
        let em = context
            .font_size()
            .min(window.content_mask().bounds.size.width / formula.width);
        Some(
            InlineElement::new(
                svg()
                    .data(formula.svg.as_bytes())
                    .text_color(context.text_style().color)
                    .w(em * formula.width)
                    .h(em * formula.height),
            )
            .with_baseline(em * formula.baseline),
        )
    }
}

fn display_math(node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let source = cx.node_source(node)?;
    let latex = match node {
        Node::Math(math) => &math.value,
        Node::Code(code) if code.lang.as_deref() == Some("math") => &code.value,
        Node::Paragraph(paragraph) if source.starts_with("$$") => {
            let [Node::InlineMath(math)] = paragraph.children.as_slice() else {
                return None;
            };
            &math.value
        }
        _ => return None,
    };
    Some(
        MarkdownNode::new("display-math", Formula::prepare(latex, MathStyle::Display)?)
            .text(source.to_owned()),
    )
}

fn render_display_math(node: &MarkdownNode, window: &mut Window, _: &mut App) -> AnyElement {
    let Some(formula) = node.data::<Formula>() else {
        return node.as_text().to_owned().into_any_element();
    };
    let text = window.text_style();
    let font_size = text.font_size.to_pixels(window.rem_size());
    div()
        .w_full()
        .flex()
        .justify_center()
        .py_1()
        .child(
            svg()
                .data(formula.svg.as_bytes())
                .text_color(text.color)
                .w(font_size * formula.width)
                .max_w_full()
                .aspect_ratio(formula.width / formula.height),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::extensions;
    use gpui::{
        Context, ListAlignment, ListState, Render, TestAppContext, Window,
        base::text::editor_host::{
            BlockNode, FlowPosition, RenderContext, collect_leaf_geometry, parse_markdown,
        },
        div, list,
        prelude::*,
        px,
    };
    use std::sync::Arc;

    struct Preview {
        block: BlockNode,
        context: RenderContext,
    }

    impl Render for Preview {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let block = self.block.clone();
            let context = self.context.clone();
            div().w(px(240.)).h(px(180.)).overflow_hidden().child(
                list(
                    ListState::new(1, ListAlignment::Top, px(0.)),
                    move |_, window, cx| {
                        block.render(
                            0,
                            FlowPosition::at(&[&block], 0, true),
                            &context,
                            window,
                            cx,
                        )
                    },
                )
                .size_full(),
            )
        }
    }

    #[gpui::test]
    fn wide_inline_math_fits_the_preview_clip(cx: &mut TestAppContext) {
        cx.update(gpui::base::init);
        let extensions = Arc::new(extensions());
        let equation = format!("起始 ${}z_9$ 结束", "x^2+".repeat(35));
        let mut blocks = parse_markdown(&equation, extensions.clone()).unwrap();
        let BlockNode::Paragraph(paragraph) = blocks.remove(0) else {
            panic!("行内公式应保留在段落中");
        };
        let (_, visual) = cx.add_window_view(|_, cx| Preview {
            block: BlockNode::Paragraph(paragraph.with_leaf_key(1)),
            context: RenderContext::from_app(cx)
                .with_markdown_extensions(extensions)
                .with_body_font_size(px(16.)),
        });
        let (_, leaves) = collect_leaf_geometry(Default::default(), || {
            visual.update(|window, cx| window.draw(cx).clear(cx));
        });
        let paragraph = &leaves[&1];
        assert_eq!(paragraph.len(), "起始 \u{fffc} 结束".len());
        let width = paragraph.bounds().size.width;
        assert!(width <= px(240.), "公式超出预览区域：{width}");
    }
}
