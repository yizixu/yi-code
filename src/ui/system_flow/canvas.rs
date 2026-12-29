use super::*;
use crate::ui::file_preview::{ZOOM_STEP_FACTOR, ZoomPan, wheel_zoom_factor};
use mermaid_rs_renderer::{Layout, LayoutConfig, NodeLayout, NodeShape, Theme, compute_layout};
use std::{cell::Cell, rc::Rc};

const PADDING: f32 = 18.;

#[derive(Default)]
pub(super) struct FlowCanvas {
    layout: Option<Arc<Layout>>,
    frame: Bounds<f32>,
    task: Option<Task<()>>,
    view: Rc<Cell<Option<Transform>>>,
    zoom: ZoomPan,
    drag: Option<Drag>,
}

#[derive(Clone, Copy)]
struct Drag {
    start: Point<Pixels>,
    frame: Bounds<f32>,
    node: Option<usize>,
    pan: (f32, f32),
    delta: (f32, f32),
}

#[derive(Clone, Copy)]
struct Transform {
    viewport: Bounds<Pixels>,
    base: (f32, f32),
    origin: Point<Pixels>,
    scale: f32,
}

impl Transform {
    fn point(&self, x: f32, y: f32) -> Point<Pixels> {
        self.origin + point(px(x * self.scale), px(y * self.scale))
    }

    fn bounds(&self, node: &NodeLayout) -> Bounds<Pixels> {
        Bounds::new(
            self.point(node.x, node.y),
            size(px(node.width * self.scale), px(node.height * self.scale)),
        )
    }
}

fn transform(viewport: Bounds<Pixels>, frame: Bounds<f32>, zoom: ZoomPan) -> Option<Transform> {
    let center = frame.center();
    let w = frame.size.width + 2. * PADDING;
    let h = frame.size.height + 2. * PADDING;
    let fit = (f32::from(viewport.size.width) / w)
        .min(f32::from(viewport.size.height) / h)
        .clamp(0.32, 1.25);
    let base = (w * fit, h * fit);
    let rect = zoom.rect_for_base(viewport, base.0, base.1)?;
    let scale = fit * zoom.scale;
    Some(Transform {
        viewport,
        base,
        origin: rect.center() - point(px(center.x * scale), px(center.y * scale)),
        scale,
    })
}

impl FlowPanel {
    pub(super) fn arrange(&mut self, cx: &mut Context<Self>) {
        let page = self.visible().page();
        let graph = page.graph();
        let offsets: Vec<_> = page
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.offset))
            .collect();
        let layout = cx.background_executor().spawn(async move {
            let mut theme = Theme::modern();
            theme.font_family =
                r#""Microsoft YaHei", "PingFang SC", "Segoe UI", sans-serif"#.into();
            theme.font_size = 14.;
            let mut config = LayoutConfig {
                node_padding_x: 20.,
                node_padding_y: 11.,
                rank_spacing: 62.,
                node_spacing: 54.,
                max_label_width_chars: 20,
                ..Default::default()
            };
            config.flowchart.routing.enable_grid_router = false;
            std::panic::catch_unwind(|| {
                let mut layout = compute_layout(&graph, &theme, &config);
                routing::align_columns(&mut layout);
                for (id, (dx, dy)) in offsets {
                    if let Some(node) = layout.nodes.get_mut(&id) {
                        node.x += dx;
                        node.y += dy;
                    }
                }
                let frame = routing::route(&mut layout);
                (layout, frame)
            })
            .ok()
        });
        self.canvas.drag = None;
        self.canvas.view.set(None);
        self.canvas.layout = None;
        self.canvas.task = Some(cx.spawn(async move |this, cx| {
            let next = layout.await;
            let _ = this.update(cx, |panel, cx| {
                if let Some((layout, frame)) = next {
                    panel.canvas.layout = Some(Arc::new(layout));
                    panel.canvas.frame = frame;
                } else {
                    panel.error = Some(
                        t(
                            "Layout failed. Undo the change or regenerate.",
                            "流程图布局失败，请撤销修改或重新生成",
                        )
                        .into(),
                    );
                }
                panel.canvas.task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn zoom_by(&mut self, factor: f32, cursor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let Some(view) = self.canvas.view.get() else {
            return;
        };
        let (w, h) = view.base;
        if self
            .canvas
            .zoom
            .zoom_at(factor, cursor, view.viewport, w, h)
        {
            cx.notify();
        }
    }

    pub(super) fn zoom_controls(&self, cx: &Context<Self>) -> Div {
        let zoom = self.canvas.zoom;
        row()
            .gap_0p5()
            .child(
                tool("flow-zoom-out", Asset::Minus, t("Zoom out", "缩小"))
                    .disabled(!zoom.can_zoom_out())
                    .on_click(
                        cx.listener(|s, _, _, cx| s.zoom_by(1. / ZOOM_STEP_FACTOR, None, cx)),
                    ),
            )
            .child(
                Button::new("flow-fit")
                    .ghost()
                    .xsmall()
                    .h(px(24.))
                    .px_1()
                    .tooltip(t("Reset view", "重置视图"))
                    .label(format!("{}%", zoom.percent()))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.canvas.zoom.reset();
                        cx.notify();
                    })),
            )
            .child(
                tool("flow-zoom-in", Asset::Plus, t("Zoom in", "放大"))
                    .disabled(!zoom.can_zoom_in())
                    .on_click(cx.listener(|s, _, _, cx| s.zoom_by(ZOOM_STEP_FACTOR, None, cx))),
            )
    }

    pub(super) fn reset_view(&mut self) {
        self.canvas.zoom.reset();
    }

    fn start_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(layout) = &self.canvas.layout else {
            return;
        };
        let Some(view) = self.canvas.view.get() else {
            return;
        };
        let node = self.visible().page().nodes.iter().rposition(|step| {
            layout
                .nodes
                .get(&step.id)
                .is_some_and(|n| view.bounds(n).contains(&position))
        });
        self.canvas.drag = Some(Drag {
            start: position,
            frame: self.canvas.frame,
            node,
            pan: self.canvas.zoom.pan,
            delta: (0., 0.),
        });
        cx.notify();
    }

    fn move_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mut drag) = self.canvas.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.canvas.drag = None;
            if drag.node.is_some() && drag.delta != (0., 0.) && self.editable() {
                self.arrange(cx);
            }
            cx.notify();
            return;
        }
        let Some(view) = self.canvas.view.get() else {
            return;
        };
        let dx = f32::from(event.position.x - drag.start.x);
        let dy = f32::from(event.position.y - drag.start.y);
        if dx.hypot(dy) < 3. && drag.delta == (0., 0.) {
            return;
        }
        if let Some(index) = drag.node
            && self.editable()
        {
            let next = (dx / view.scale, dy / view.scale);
            if next == drag.delta {
                return;
            }
            let Some(layout) = self.canvas.layout.as_mut().map(Arc::make_mut) else {
                return;
            };
            let Some(node) = layout.nodes.get_mut(&self.doc.page().nodes[index].id) else {
                return;
            };
            node.x += next.0 - drag.delta.0;
            node.y += next.1 - drag.delta.1;
            drag.delta = next;
            self.canvas.frame = routing::route(layout);
        } else {
            drag.delta = (dx, dy);
            let (w, h) = view.base;
            self.canvas.zoom.set_pan_clamped(
                (drag.pan.0 + dx, drag.pan.1 + dy),
                view.viewport,
                w,
                h,
            );
        }
        self.canvas.drag = Some(drag);
        cx.notify();
    }

    fn end_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.canvas.drag.take() else {
            return;
        };
        if self.editable() {
            if drag.delta == (0., 0.) {
                self.select_node(drag.node, window, cx);
            } else if let Some(index) = drag.node {
                let creating = self.edit.as_ref().is_some_and(|edit| edit.creating);
                if !creating {
                    self.remember();
                }
                let step = &mut self.doc.page_mut().nodes[index];
                step.offset.0 += drag.delta.0;
                step.offset.1 += drag.delta.1;
                if !creating {
                    self.save();
                }
            }
        }
        cx.notify();
    }

    pub(super) fn chart(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Stateful<Div> {
        let view = self.canvas.view.clone();
        let layout = self.canvas.layout.clone();
        // Hold the viewport steady until the drag ends, even if a return path moves outside it.
        let frame = self.canvas.drag.map_or(self.canvas.frame, |d| d.frame);
        let zoom = self.canvas.zoom;
        let selected = self
            .edit
            .as_ref()
            .map(|edit| self.doc.page().nodes[edit.index].id.clone());
        let chart = gpui::canvas(
            move |bounds, _, _| {
                let next = transform(bounds, frame, zoom);
                view.set(next);
                next
            },
            move |_, view, window, cx| {
                let (Some(layout), Some(view)) = (layout, view) else {
                    return;
                };
                paint_chart(&layout, view, selected.as_deref(), window, cx);
            },
        )
        .absolute()
        .inset_0()
        .size_full();
        div()
            .id("flow-canvas")
            .role(Role::Image)
            .aria_label(tf!("{} flowchart", "{}流程图", self.visible().page().name))
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .rounded(px(12.))
            .overflow_hidden()
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.inset)
            .when(self.canvas.drag.is_some(), |d| d.cursor_grabbing())
            .when(self.canvas.drag.is_none(), |d| d.cursor_grab())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, _, cx| s.start_drag(e.position, cx)),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| s.move_drag(e, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, w, cx| s.end_drag(w, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, w, cx| s.end_drag(w, cx)),
            )
            .on_scroll(cx.listener(|s, event: &ScrollEvent, _, cx| {
                if let Some(factor) = wheel_zoom_factor(event.delta) {
                    s.zoom_by(factor, Some(event.position), cx);
                    cx.stop_propagation();
                }
            }))
            .child(chart)
    }
}

fn paint_connector(
    points: &[(f32, f32)],
    view: Transform,
    color: Hsla,
    active: bool,
    window: &mut Window,
) {
    let [.., before, end] = points else { return };
    let scale = view.scale;
    let width = if active { 2. } else { 1.4 };
    let mut path = PathBuilder::stroke(px((width * scale).max(1.)));
    let screen = |p: (f32, f32)| view.point(p.0, p.1);
    path.move_to(screen(points[0]));
    for triple in points.windows(3) {
        let corner = screen(triple[1]);
        let incoming = screen(triple[0]) - corner;
        let outgoing = screen(triple[2]) - corner;
        let in_len = incoming.magnitude() as f32;
        let out_len = outgoing.magnitude() as f32;
        let radius = (9. * scale).min(in_len * 0.5).min(out_len * 0.5);
        if radius > 0. {
            path.line_to(corner + incoming * (radius / in_len));
            path.curve_to(corner + outgoing * (radius / out_len), corner);
        }
    }
    let last = screen(*end) - screen(*before);
    let length = last.magnitude() as f32;
    if length == 0. {
        return;
    }
    let dir = last / length;
    let tip = screen(*end) - dir * scale;
    let head = (7.5 * scale).min(length * 0.5);
    let base = tip - dir * head;
    let wing = point(-dir.y, dir.x) * (head * 0.51);
    path.line_to(tip - dir * (head * 0.65));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
    let mut arrow = PathBuilder::fill();
    arrow.add_polygon(&[tip, base - wing, base + wing], true);
    if let Ok(arrow) = arrow.build() {
        window.paint_path(arrow, color);
    }
}

fn paint_chart(
    layout: &Layout,
    view: Transform,
    selected: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    let surfaces = Surfaces::new(cx);
    let ring = cx.theme().ring;
    let text = cx.theme().foreground;
    let bg = surfaces.terminal;
    let scale = view.scale;
    let mut labels = Vec::new();
    for edge in &layout.edges {
        let active = selected == Some(&edge.from) || selected == Some(&edge.to);
        let color = if active { ring } else { surfaces.sub };
        paint_connector(&edge.points, view, color, active, window);
        if let (Some(label), Some((x, y))) = (&edge.label, edge.label_anchor) {
            labels.push((label, view.point(x, y), color));
        }
    }
    for (label, center, color) in labels {
        let dimensions = routing::label_size(label);
        let rect = Bounds::centered_at(
            center,
            size(px(dimensions.width * scale), px(dimensions.height * scale)),
        );
        window.paint_quad(quad(
            rect,
            px(6. * scale),
            bg,
            px(1.),
            color.opacity(0.3),
            BorderStyle::Solid,
        ));
        paint_text(&label.lines, center, 12. * scale, color, window, cx);
    }
    for node in layout.nodes.values().filter(|node| !node.hidden) {
        let rect = view.bounds(node);
        let center = rect.center();
        let active = selected == Some(&node.id);
        let color = if active {
            ring
        } else {
            match node.shape {
                NodeShape::Diamond => surfaces.warning,
                NodeShape::Stadium => surfaces.positive,
                _ => surfaces.info,
            }
        };
        let fill = bg.blend(color.opacity(if active { 0.23 } else { 0.11 }));
        let stroke = px((scale * if active { 2.5 } else { 1.25 }).max(1.));
        if node.shape == NodeShape::Diamond {
            let points = [
                point(center.x, rect.top()),
                point(rect.right(), center.y),
                point(center.x, rect.bottom()),
                point(rect.left(), center.y),
            ];
            for (mut path, tint) in [
                (PathBuilder::fill(), fill),
                (PathBuilder::stroke(stroke), color),
            ] {
                path.add_polygon(&points, true);
                if let Ok(path) = path.build() {
                    window.paint_path(path, tint);
                }
            }
        } else {
            let radius = if node.shape == NodeShape::Stadium {
                rect.size.height * 0.5
            } else {
                px(9. * scale)
            };
            window.paint_quad(quad(rect, radius, fill, stroke, color, BorderStyle::Solid));
        }
        paint_text(&node.label.lines, center, 14. * scale, text, window, cx);
    }
}

fn paint_text(
    lines: &[String],
    center: Point<Pixels>,
    font_size: f32,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let height = px(font_size * 1.45);
    for (i, line) in lines.iter().enumerate() {
        let run = TextRun {
            len: line.len(),
            font: window.text_style().font(),
            color,
            ..Default::default()
        };
        let shaped =
            window
                .text_system()
                .shape_line(line.clone().into(), px(font_size), &[run], None);
        let origin = point(
            center.x - shaped.width * 0.5,
            center.y + height * (i as f32 - lines.len() as f32 * 0.5),
        );
        let _ = shaped.paint(origin, height, TextAlign::Left, None, window, cx);
    }
}
