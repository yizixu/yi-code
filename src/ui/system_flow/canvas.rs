use super::*;
use crate::ui::file_preview::{ZOOM_STEP_FACTOR, ZoomPan, wheel_zoom_factor};
use mermaid_rs_renderer::{Layout, LayoutConfig, NodeLayout, NodeShape, Theme, compute_layout};
use std::{cell::Cell, collections::HashMap, rc::Rc};

const PADDING: f32 = 22.;

#[derive(Default)]
pub(super) struct FlowCanvas {
    layout: Option<Arc<Layout>>,
    frame: Bounds<f32>,
    task: Option<Task<()>>,
    view: Rc<Cell<Option<Transform>>>,
    zoom: ZoomPan,
    drag: Option<Drag>,
    hovered: Option<usize>,
    last_click: Option<(usize, std::time::Instant)>,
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
    let w = (frame.size.width + 2. * PADDING).max(1.);
    let h = (frame.size.height + 2. * PADDING).max(1.);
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
        let page = self.visible().page().clone();
        let mut graph = page.graph();
        let font_family = cx.theme().font_family.clone();
        let text_system = cx.text_system().clone();
        let offsets: Vec<_> = page
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.offset))
            .collect();

        // Measure wrapped text on the UI thread with the exact GPUI font stack used
        // in `paint_text` so box geometry strictly matches rendered glyph widths.
        let measure = |text: &str, font_size: f32| -> f32 {
            if text.is_empty() {
                return 0.;
            }
            let wts = gpui::WindowTextSystem::new(text_system.clone());
            let run = TextRun {
                len: text.len(),
                font: Font {
                    family: font_family.clone(),
                    ..Default::default()
                },
                color: gpui::black(),
                ..Default::default()
            };
            f32::from(
                wts.shape_line(text.to_owned().into(), px(font_size), &[run], None)
                    .width,
            )
        };

        let mut node_blocks = HashMap::with_capacity(page.nodes.len());
        for step in &page.nodes {
            let shape = match step.kind {
                Kind::Step => NodeShape::RoundRect,
                Kind::Decision => NodeShape::Diamond,
                Kind::Terminal => NodeShape::Stadium,
            };
            let block = routing::wrap_and_measure_block(
                &step.label,
                routing::NODE_FONT_SIZE,
                routing::LINE_HEIGHT_FACTOR,
                routing::max_text_width_for_shape(shape),
                &measure,
            );
            if let Some(node) = graph.nodes.get_mut(&step.id) {
                node.label = block.lines.join("\n");
            }
            node_blocks.insert(step.id.clone(), block);
        }

        let mut edge_blocks = Vec::with_capacity(graph.edges.len());
        for edge in &mut graph.edges {
            let block = edge.label.clone().map(|label| {
                let block = routing::wrap_and_measure_block(
                    &label,
                    routing::EDGE_FONT_SIZE,
                    routing::LINE_HEIGHT_FACTOR,
                    routing::EDGE_LABEL_MAX_TEXT_WIDTH,
                    &measure,
                );
                edge.label = Some(block.lines.join("\n"));
                block
            });
            edge_blocks.push(block);
        }

        let layout = cx.background_executor().spawn(async move {
            let mut theme = Theme::modern();
            theme.font_family =
                r#""Microsoft YaHei", "PingFang SC", "Segoe UI", sans-serif"#.into();
            theme.font_size = routing::NODE_FONT_SIZE;
            let mut config = LayoutConfig {
                node_padding_x: 20.,
                node_padding_y: 12.,
                rank_spacing: 70.,
                node_spacing: 58.,
                max_label_width_chars: 18,
                ..Default::default()
            };
            config.flowchart.order_passes = 16;
            config.flowchart.auto_spacing.enabled = false;
            config.flowchart.routing.enable_grid_router = false;
            std::panic::catch_unwind(|| {
                let mut layout = compute_layout(&graph, &theme, &config);
                routing::apply_measured_blocks(&mut layout, &node_blocks, &edge_blocks);
                routing::spread_overlapping_nodes(&mut layout);
                routing::untwist_ranks(&mut layout);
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
        self.canvas.hovered = None;
        self.canvas.view.set(None);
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

    pub(super) fn zoom_controls(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let zoom = self.canvas.zoom;
        row()
            .gap_0p5()
            .px_1()
            .py_0p5()
            .rounded(px(9.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card.opacity(0.92))
            .shadow(Surfaces::pane_shadow(cx))
            .child(
                tool("flow-zoom-out", Asset::Minus, t("Zoom out", "缩小"))
                    .size(px(22.))
                    .disabled(!zoom.can_zoom_out())
                    .on_click(
                        cx.listener(|s, _, _, cx| s.zoom_by(1. / ZOOM_STEP_FACTOR, None, cx)),
                    ),
            )
            .child(
                Button::new("flow-fit")
                    .ghost()
                    .xsmall()
                    .h(px(22.))
                    .px_1p5()
                    .rounded(px(6.))
                    .tooltip(t("Reset view (100%)", "重置视图（100%）"))
                    .label(format!("{}%", zoom.percent()))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.canvas.zoom.reset();
                        cx.notify();
                    })),
            )
            .child(
                tool("flow-zoom-in", Asset::Plus, t("Zoom in", "放大"))
                    .size(px(22.))
                    .disabled(!zoom.can_zoom_in())
                    .on_click(cx.listener(|s, _, _, cx| s.zoom_by(ZOOM_STEP_FACTOR, None, cx))),
            )
    }

    pub(super) fn reset_view(&mut self) {
        self.canvas.zoom.reset();
    }

    fn hit_test_node(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.canvas.layout.as_ref()?;
        let view = self.canvas.view.get()?;
        self.visible().page().nodes.iter().rposition(|step| {
            layout
                .nodes
                .get(&step.id)
                .is_some_and(|n| view.bounds(n).contains(&position))
        })
    }

    fn start_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.canvas.layout.is_none() || self.canvas.view.get().is_none() {
            return;
        }
        let node = self.hit_test_node(position);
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
            let next_hover = self.hit_test_node(event.position);
            if next_hover != self.canvas.hovered {
                self.canvas.hovered = next_hover;
                cx.notify();
            }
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
        if drag.delta == (0., 0.) {
            let is_double = drag.node.is_some()
                && self.canvas.last_click.is_some_and(|(prev, at)| {
                    Some(prev) == drag.node && at.elapsed() < Duration::from_millis(420)
                });
            if is_double
                && let Some(index) = drag.node
                && let Some(target_page) = self.module_page_for_node(index)
            {
                self.canvas.last_click = None;
                self.switch_page(target_page, window, cx);
                return;
            }
            self.canvas.last_click = drag.node.map(|i| (i, std::time::Instant::now()));
            if self.editable() {
                self.select_node(drag.node, window, cx);
            }
        } else if self.editable()
            && let Some(index) = drag.node
        {
            let before = self.doc.page().clone();
            let step = &mut self.doc.page_mut().nodes[index];
            step.offset.0 += drag.delta.0;
            step.offset.1 += drag.delta.1;
            self.push_history(before);
            self.sync_edit_session_snapshot();
            self.save();
        }
        cx.notify();
    }

    fn open_canvas_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hit = self.hit_test_node(position);
        let editable = self.editable();
        let can_delete = hit.is_some() && self.doc.page().nodes.len() > 1;
        let module_page = hit.and_then(|idx| self.module_page_for_node(idx));
        let weak = cx.weak_entity();
        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
            if let Some(index) = hit {
                if editable {
                    let w1 = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("Edit node", "编辑节点"))
                            .icon(Asset::Pencil)
                            .on_click(move |_, w, cx| {
                                let _ = w1.update(cx, |s, cx| s.select_node(Some(index), w, cx));
                            }),
                    );
                    let w2 = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("Add next step", "新增后续步骤"))
                            .icon(Asset::Plus)
                            .on_click(move |_, w, cx| {
                                let _ = w2.update(cx, |s, cx| s.add_step(Some(index), w, cx));
                            }),
                    );
                    menu = menu.separator();
                    for kind in [Kind::Step, Kind::Decision, Kind::Terminal] {
                        let wk = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tf!("Set type: {}", "切换为{}", kind.name()))
                                .on_click(move |_, _, cx| {
                                    let _ = wk.update(cx, |s, cx| s.set_node_kind(index, kind, cx));
                                }),
                        );
                    }
                }
                if let Some(target) = module_page {
                    let wm = weak.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t("Open linked flow", "打开关联子图"))
                            .icon(Asset::Layers)
                            .on_click(move |_, w, cx| {
                                let _ = wm.update(cx, |s, cx| s.switch_page(target, w, cx));
                            }),
                    );
                }
                if editable {
                    let wd = weak.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t("Delete node", "删除节点"))
                            .icon(Asset::Trash)
                            .disabled(!can_delete)
                            .on_click(move |_, _, cx| {
                                let _ = wd.update(cx, |s, cx| s.remove_node_by_index(index, cx));
                            }),
                    );
                }
            } else {
                if editable {
                    let wa = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("Add standalone node", "新建独立节点"))
                            .icon(Asset::Plus)
                            .on_click(move |_, w, cx| {
                                let _ = wa.update(cx, |s, cx| s.add_step(None, w, cx));
                            }),
                    );
                    let wl = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("Auto layout", "自动排版"))
                            .icon(Asset::LayoutGrid)
                            .on_click(move |_, _, cx| {
                                let _ = wl.update(cx, |s, cx| s.auto_layout(cx));
                            }),
                    );
                }
                let wr = weak.clone();
                menu = menu.item(
                    PopupMenuItem::new(t("Reset view (100%)", "重置视图（100%）"))
                        .icon(Asset::RotateCcw)
                        .on_click(move |_, _, cx| {
                            let _ = wr.update(cx, |s, cx| {
                                s.reset_view();
                                cx.notify();
                            });
                        }),
                );
                let wc = weak.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new(t("Copy Mermaid source", "复制 Mermaid 源码"))
                        .icon(Asset::Copy)
                        .on_click(move |_, _, cx| {
                            let _ = wc.update(cx, |s, cx| s.copy_mermaid(cx));
                        }),
                );
            }
            menu
        });
        let sub = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.canvas_menu = None;
            cx.notify();
        });
        self.canvas_menu = Some(FlowMenu {
            position,
            menu,
            _dismiss: sub,
        });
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
            .and_then(|edit| self.doc.page().nodes.get(edit.index))
            .map(|step| step.id.clone());
        let hovered = self
            .canvas
            .hovered
            .and_then(|idx| self.visible().page().nodes.get(idx))
            .map(|step| step.id.clone());
        let linked_ids: Vec<String> = self
            .visible()
            .page()
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(idx, step)| self.module_page_for_node(idx).map(|_| step.id.clone()))
            .collect();
        let frosted = self.frosted_glass;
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
                paint_chart(
                    &layout,
                    view,
                    selected.as_deref(),
                    hovered.as_deref(),
                    &linked_ids,
                    frosted,
                    window,
                    cx,
                );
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
            .when(
                self.canvas.drag.is_none() && self.canvas.hovered.is_some(),
                |d| d.cursor_pointer(),
            )
            .when(
                self.canvas.drag.is_none() && self.canvas.hovered.is_none(),
                |d| d.cursor_grab(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, _, cx| s.start_drag(e.position, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|s, e: &MouseDownEvent, w, cx| {
                    cx.stop_propagation();
                    s.open_canvas_menu(e.position, w, cx);
                }),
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
            .child(
                div()
                    .absolute()
                    .left(px(10.))
                    .bottom(px(10.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(self.zoom_controls(surfaces, cx)),
            )
            .when(
                self.canvas.layout.is_none() && self.canvas.task.is_some(),
                |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                row()
                                    .gap_2()
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(surfaces.line)
                                    .bg(surfaces.card)
                                    .child(
                                        gpui::component::spinner::Spinner::new().with_size(px(14.)),
                                    )
                                    .child(hint(t("Laying out…", "正在排版…"), cx)),
                            ),
                    )
                },
            )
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

#[allow(clippy::too_many_arguments)]
fn paint_chart(
    layout: &Layout,
    view: Transform,
    selected: Option<&str>,
    hovered: Option<&str>,
    linked_ids: &[String],
    frosted: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let surfaces = Surfaces::for_mode(frosted, cx);
    let ring = cx.theme().ring;
    let text = cx.theme().foreground;
    let font_family = cx.theme().font_family.clone();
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
            color.opacity(0.32),
            BorderStyle::Solid,
        ));
        paint_text(
            &label.lines,
            center,
            routing::EDGE_FONT_SIZE * scale,
            Some((dimensions.width - 8.) * scale),
            &font_family,
            color,
            window,
            cx,
        );
    }
    for node in layout.nodes.values().filter(|node| !node.hidden) {
        let rect = view.bounds(node);
        let center = rect.center();
        let active = selected == Some(&node.id);
        let is_hovered = !active && hovered == Some(&node.id);
        let base_color = match node.shape {
            NodeShape::Diamond => surfaces.warning,
            NodeShape::Stadium => surfaces.positive,
            _ => surfaces.info,
        };
        let color = if active { ring } else { base_color };
        let fill = bg.blend(color.opacity(if active {
            0.24
        } else if is_hovered {
            0.18
        } else {
            0.11
        }));
        let stroke = px((scale
            * if active {
                2.4
            } else if is_hovered {
                1.8
            } else {
                1.25
            })
        .max(1.));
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
        let max_inner_w = routing::inner_text_width(node) * scale;
        paint_text(
            &node.label.lines,
            center,
            routing::NODE_FONT_SIZE * scale,
            Some(max_inner_w),
            &font_family,
            text,
            window,
            cx,
        );
        if linked_ids.iter().any(|id| id == &node.id) && node.shape != NodeShape::Diamond {
            let badge_r = (3.5 * scale).max(2.5);
            let badge_center = point(rect.right() - px(8. * scale), rect.top() + px(8. * scale));
            let badge = Bounds::centered_at(badge_center, size(px(badge_r * 2.), px(badge_r * 2.)));
            window.paint_quad(quad(
                badge,
                px(badge_r),
                ring.opacity(0.9),
                px(0.),
                transparent_black(),
                BorderStyle::Solid,
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text(
    lines: &[String],
    center: Point<Pixels>,
    mut font_size: f32,
    max_inner_width: Option<f32>,
    font_family: &SharedString,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let shape_all = |size_px: f32, window: &mut Window| {
        let mut shaped = Vec::with_capacity(lines.len());
        let mut max_w = 0.0f32;
        for line in lines {
            let run = TextRun {
                len: line.len(),
                font: Font {
                    family: font_family.clone(),
                    ..Default::default()
                },
                color,
                ..Default::default()
            };
            let s = window
                .text_system()
                .shape_line(line.clone().into(), px(size_px), &[run], None);
            max_w = max_w.max(f32::from(s.width));
            shaped.push(s);
        }
        (shaped, max_w)
    };

    let (mut shaped_lines, max_w) = shape_all(font_size, window);
    if let Some(limit) = max_inner_width
        && limit > 0.
        && max_w > limit
    {
        let ratio = (limit / max_w).clamp(0.82, 1.0);
        if ratio < 0.99 {
            font_size *= ratio;
            (shaped_lines, _) = shape_all(font_size, window);
        }
    }

    let height = px(font_size * routing::LINE_HEIGHT_FACTOR);
    for (i, shaped) in shaped_lines.into_iter().enumerate() {
        let origin = point(
            center.x - shaped.width * 0.5,
            center.y + height * (i as f32 - lines.len() as f32 * 0.5),
        );
        let _ = shaped.paint(origin, height, TextAlign::Left, None, window, cx);
    }
}
