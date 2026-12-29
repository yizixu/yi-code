use super::*;
use crate::ui::file_preview::{ZOOM_STEP_FACTOR, ZoomPan, wheel_zoom_factor};
use mermaid_rs_renderer::{Layout, LayoutConfig, NodeLayout, NodeShape, Theme, compute_layout};
use std::{cell::Cell, collections::HashMap, rc::Rc};

const PADDING: f32 = 18.;

#[derive(Default)]
pub(super) struct FlowCanvas {
    layout: Option<Arc<Layout>>,
    task: Option<Task<()>>,
    view: Rc<Cell<Option<Transform>>>,
    zoom: ZoomPan,
    drag: Option<Drag>,
}

#[derive(Clone, Copy)]
struct Drag {
    start: Point<Pixels>,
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

    fn bounds(&self, node: &NodeLayout, offset: (f32, f32)) -> Bounds<Pixels> {
        Bounds::new(
            self.point(node.x + offset.0, node.y + offset.1),
            size(px(node.width * self.scale), px(node.height * self.scale)),
        )
    }
}

fn transform(
    viewport: Bounds<Pixels>,
    center: (f32, f32),
    extent: (f32, f32),
    zoom: ZoomPan,
) -> Option<Transform> {
    let w = 2. * (extent.0 + PADDING);
    let h = 2. * (extent.1 + PADDING);
    let fit = (f32::from(viewport.size.width) / w)
        .min(f32::from(viewport.size.height) / h)
        .clamp(0.32, 1.25);
    let base = (w * fit, h * fit);
    let rect = zoom.rect_for_base(viewport, base.0, base.1)?;
    let scale = fit * zoom.scale;
    Some(Transform {
        viewport,
        base,
        origin: rect.center() - point(px(center.0 * scale), px(center.1 * scale)),
        scale,
    })
}

impl FlowPanel {
    pub(super) fn arrange(&mut self, cx: &mut Context<Self>) {
        let graph = self.visible().page().graph();
        let layout = cx.background_executor().spawn(async move {
            let mut theme = Theme::modern();
            theme.font_family =
                r#""Microsoft YaHei", "PingFang SC", "Segoe UI", sans-serif"#.into();
            theme.font_size = 14.;
            let config = LayoutConfig {
                node_padding_x: 20.,
                node_padding_y: 11.,
                rank_spacing: 52.,
                node_spacing: 36.,
                max_label_width_chars: 20,
                ..Default::default()
            };
            std::panic::catch_unwind(|| {
                let mut layout = compute_layout(&graph, &theme, &config);
                route_decisions(&mut layout);
                layout
            })
            .ok()
        });
        self.canvas.drag = None;
        self.canvas.view.set(None);
        self.canvas.layout = None;
        self.canvas.task = Some(cx.spawn(async move |this, cx| {
            let next = layout.await;
            let _ = this.update(cx, |panel, cx| {
                panel.canvas.layout = next.map(Arc::new);
                if panel.canvas.layout.is_none() {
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
                .is_some_and(|n| view.bounds(n, step.offset).contains(&position))
        });
        self.canvas.drag = Some(Drag {
            start: position,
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
        if drag.node.is_some() && self.editable() {
            drag.delta = (dx / view.scale, dy / view.scale);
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
        let center = layout
            .as_ref()
            .map(|l| (l.width * 0.5, l.height * 0.5))
            .unwrap_or_default();
        let mut extent = center;
        let zoom = self.canvas.zoom;
        let selected = self
            .edit
            .as_ref()
            .map(|edit| self.doc.page().nodes[edit.index].id.clone());
        let mut offsets = HashMap::new();
        for (i, node) in self.visible().page().nodes.iter().enumerate() {
            let mut offset = node.offset;
            // Keep the scale steady while dragging. Fit the new position on release.
            if let Some(n) = layout.as_ref().and_then(|l| l.nodes.get(&node.id)) {
                let x = n.x + n.width * 0.5 + offset.0;
                let y = n.y + n.height * 0.5 + offset.1;
                extent.0 = extent.0.max((x - center.0).abs() + n.width * 0.5);
                extent.1 = extent.1.max((y - center.1).abs() + n.height * 0.5);
            }
            if self.editable()
                && let Some(drag) = self.canvas.drag
                && drag.node == Some(i)
            {
                offset.0 += drag.delta.0;
                offset.1 += drag.delta.1;
            }
            offsets.insert(node.id.clone(), offset);
        }
        let chart = gpui::canvas(
            move |bounds, _, _| {
                let next = transform(bounds, center, extent, zoom);
                view.set(next);
                next
            },
            move |_, view, window, cx| {
                let (Some(layout), Some(view)) = (layout, view) else {
                    return;
                };
                paint_chart(&layout, view, &offsets, selected.as_deref(), window, cx);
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

// A pair of exits on the next row shares the bottom tip of the diamond.
fn route_decisions(layout: &mut Layout) {
    for node in layout
        .nodes
        .values()
        .filter(|n| n.shape == NodeShape::Diamond)
    {
        let mut exits = layout.edges.iter_mut().filter(|e| e.from == node.id);
        let (Some(a), Some(b), None) = (exits.next(), exits.next(), exits.next()) else {
            continue;
        };
        let x = node.x + node.width * 0.5;
        let y = node.y + node.height;
        let first = &layout.nodes[&a.to];
        let second = &layout.nodes[&b.to];
        let ax = first.x + first.width * 0.5;
        let bx = second.x + second.width * 0.5;
        let gap = first.y.min(second.y) - y;
        if !(36.0..=100.0).contains(&gap)
            || (first.y + first.height * 0.5 - second.y - second.height * 0.5).abs() > 1.
            || (ax - x) * (bx - x) >= 0.
        {
            continue;
        }
        let mid = y + gap * 0.5;
        for (edge, end_x, end_y) in [(a, ax, first.y), (b, bx, second.y)] {
            edge.points = vec![(x, y), (x, mid), (end_x, mid), (end_x, end_y)];
            let width = edge.label.as_ref().map_or(0., |label| label.width + 14.);
            let label_x = if (end_x - x).abs() < width + 10. {
                end_x
            } else {
                (x + end_x) * 0.5
            };
            edge.label_anchor = Some((label_x, mid));
        }
    }
}

fn paint_chart(
    layout: &Layout,
    view: Transform,
    offsets: &HashMap<String, (f32, f32)>,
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
        let from = offsets[&edge.from];
        let to = offsets[&edge.to];
        let active = selected == Some(&edge.from) || selected == Some(&edge.to);
        let color = if active { ring } else { surfaces.sub };
        let mut path = PathBuilder::stroke(px((if active { 2.2 } else { 1.5 } * scale).max(1.)));
        // Preserve the router's bends and move both endpoints with their nodes.
        let segments = edge.points.len().saturating_sub(1).max(1);
        let mut last = Point::default();
        for (i, &(x, y)) in edge.points.iter().enumerate() {
            let t = i as f32 / segments as f32;
            let p = view.point(
                x + from.0 * (1. - t) + to.0 * t,
                y + from.1 * (1. - t) + to.1 * t,
            );
            if i == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
            if i == segments {
                let angle = f32::from(p.y - last.y).atan2(f32::from(p.x - last.x));
                let wing = |a: f32| p - point(px(a.cos() * 8. * scale), px(a.sin() * 8. * scale));
                let mut arrow = PathBuilder::fill();
                arrow.add_polygon(&[p, wing(angle - 0.47), wing(angle + 0.47)], true);
                if let Ok(arrow) = arrow.build() {
                    window.paint_path(arrow, color);
                }
            }
            last = p;
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
        if let (Some(label), Some((x, y))) = (&edge.label, edge.label_anchor) {
            let center = view.point(x + (from.0 + to.0) * 0.5, y + (from.1 + to.1) * 0.5);
            labels.push((label, center, color));
        }
    }
    for (label, center, color) in labels {
        let rect = Bounds::centered_at(
            center,
            size(
                px((label.width + 14.) * scale),
                px((label.height + 2.) * scale),
            ),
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
        let rect = view.bounds(node, offsets[&node.id]);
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
