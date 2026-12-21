use super::*;
use gpui::component::scroll::ScrollableElement;

/// A clipped vertical scroller with an optional overlay scrollbar.
#[derive(IntoElement)]
pub(super) struct VerticalScroll {
    content: Stateful<Div>,
    style: StyleRefinement,
    handle: Option<ScrollHandle>,
    scrollbar: bool,
}

impl VerticalScroll {
    pub(super) fn new(content: Stateful<Div>) -> Self {
        Self {
            content,
            style: StyleRefinement::default(),
            handle: None,
            scrollbar: false,
        }
    }

    pub(super) fn track_scroll(mut self, handle: &ScrollHandle) -> Self {
        self.handle = Some(handle.clone());
        self
    }

    pub(super) fn scrollbar(mut self) -> Self {
        self.scrollbar = true;
        self
    }
}

impl Styled for VerticalScroll {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

fn should_stop_vertical_scroll(after_y: f32, delta_y: f32, max_y: f32) -> bool {
    if max_y <= 0. || delta_y == 0. {
        return false;
    }
    let before_y = after_y - delta_y;
    if delta_y < 0. {
        before_y > -max_y + 0.5
    } else {
        before_y < -0.5
    }
}

impl RenderOnce for VerticalScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = Element::id(&self.content).expect("滚动区域需要元素 ID");
        let handle = self.handle.unwrap_or_else(|| {
            window
                .use_keyed_state((id, "scroll-handle"), cx, |_, _| ScrollHandle::new())
                .read(cx)
                .clone()
        });
        let scroll_handle = handle.clone();
        col()
            .relative()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .refine_style(&self.style)
            // Runs in bubble phase right after `self.content`'s built-in scroll
            // handler: stop propagation when this scroller absorbed the wheel
            // step, and let outer scrollers take over only at the boundaries.
            .on_scroll(move |event, window, cx| {
                let delta = event.delta.pixel_delta(window.line_height());
                let delta_y = if !delta.y.is_zero() { delta.y } else { delta.x };
                let max_y = scroll_handle.max_offset().y;
                let after = scroll_handle.offset();
                let clamped_y = after.y.clamp(-max_y, px(0.));
                if clamped_y != after.y {
                    scroll_handle.set_offset(point(after.x, clamped_y));
                }
                if should_stop_vertical_scroll(
                    f32::from(after.y),
                    f32::from(delta_y),
                    f32::from(max_y),
                ) {
                    cx.stop_propagation();
                }
            })
            .child(
                self.content
                    .flex_auto()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&handle),
            )
            .when(self.scrollbar, |d| d.vertical_scrollbar(&handle))
    }
}

const HORIZONTAL_TAB_REVEAL_PADDING: f32 = 8.0;

/// Computes the minimal horizontal `ScrollHandle` offset (`<= 0`, clamped to
/// `[-max_x, 0]`) that keeps `[child_left, child_right]` fully visible inside
/// `[viewport_left, viewport_right]`, preserving `edge_padding` breathing room
/// when space allows.
pub(super) fn horizontal_reveal_offset(
    viewport_left: f32,
    viewport_right: f32,
    child_left: f32,
    child_right: f32,
    current_x: f32,
    max_x: f32,
    edge_padding: f32,
) -> f32 {
    let viewport_width = viewport_right - viewport_left;
    if viewport_width <= 0.0 || max_x <= 0.0 {
        return 0.0;
    }
    let current = current_x.clamp(-max_x, 0.0);
    let child_width = (child_right - child_left).max(0.0);
    let pad = edge_padding
        .max(0.0)
        .min(((viewport_width - child_width) * 0.5).max(0.0));

    let next = if child_width >= viewport_width {
        viewport_left - child_left
    } else if child_left + current < viewport_left {
        (viewport_left + pad) - child_left
    } else if child_right + current > viewport_right {
        (viewport_right - pad) - child_right
    } else {
        current
    };
    next.clamp(-max_x, 0.0)
}

/// Immediately updates `handle`'s horizontal scroll offset so direct child
/// `index` is inside the visible viewport.
///
/// Returns `None` when the container or child has not been laid out yet (so
/// callers should retry on the next prepaint rather than marking the reveal
/// complete), `Some(true)` when the offset changed and a next-frame redraw
/// should be scheduled, and `Some(false)` when the tab was already visible.
pub(super) fn reveal_horizontal_tab(handle: &ScrollHandle, index: usize) -> Option<bool> {
    let viewport = handle.bounds();
    if f32::from(viewport.size.width) <= 1.0 {
        return None;
    }
    let child = handle.bounds_for_item(index)?;
    let offset = handle.offset();
    let max_x = f32::from(handle.max_offset().x);
    let next_x = horizontal_reveal_offset(
        f32::from(viewport.left()),
        f32::from(viewport.right()),
        f32::from(child.left()),
        f32::from(child.right()),
        f32::from(offset.x),
        max_x,
        HORIZONTAL_TAB_REVEAL_PADDING,
    );
    if (next_x - f32::from(offset.x)).abs() > 0.5 {
        handle.set_offset(point(px(next_x), offset.y));
        Some(true)
    } else {
        Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::{horizontal_reveal_offset, reveal_horizontal_tab, should_stop_vertical_scroll};
    use gpui::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
        SharedString, StatefulInteractiveElement as _, Styled as _, TestAppContext, Window,
        base::Tabs as BaseTabs, div, px,
    };

    #[test]
    fn nested_vertical_scroll_stops_propagation_until_boundaries() {
        // Non-overflowing container always propagates.
        assert!(!should_stop_vertical_scroll(-40.0, -40.0, 0.0));
        assert!(!should_stop_vertical_scroll(40.0, 40.0, 0.0));

        // Scrolling down from top or middle stops outer scroll.
        assert!(should_stop_vertical_scroll(-40.0, -40.0, 200.0));
        assert!(should_stop_vertical_scroll(-220.0, -40.0, 200.0));
        // Already at bottom (before_y == -200): propagate to outer.
        assert!(!should_stop_vertical_scroll(-240.0, -40.0, 200.0));

        // Scrolling up from bottom or middle stops outer scroll.
        assert!(should_stop_vertical_scroll(-160.0, 40.0, 200.0));
        assert!(should_stop_vertical_scroll(20.0, 40.0, 200.0));
        // Already at top (before_y == 0): propagate to outer.
        assert!(!should_stop_vertical_scroll(40.0, 40.0, 200.0));
    }

    #[test]
    fn horizontal_reveal_offset_keeps_visible_and_scrolls_clipped_tabs() {
        // Viewport [100, 400] (width 300), total content [100, 900] (max_x = 500).
        // Already visible tab does not shift scroll offset.
        assert_eq!(
            horizontal_reveal_offset(100., 400., 120., 220., 0., 500., 8.),
            0.0
        );
        // Tab clipped on right scrolls left with 8px breathing room.
        assert_eq!(
            horizontal_reveal_offset(100., 400., 600., 700., 0., 500., 8.),
            -308.0
        );
        // Rightmost tab clamps cleanly to -max_x.
        assert_eq!(
            horizontal_reveal_offset(100., 400., 800., 900., 0., 500., 8.),
            -500.0
        );
        // Tab clipped on left scrolls right with 8px breathing room.
        assert_eq!(
            horizontal_reveal_offset(100., 400., 300., 400., -500., 500., 8.),
            -192.0
        );
        // Leftmost tab clamps cleanly to 0.
        assert_eq!(
            horizontal_reveal_offset(100., 400., 100., 200., -500., 500., 8.),
            0.0
        );
        // Tab wider than viewport aligns its left edge to viewport left.
        assert_eq!(
            horizontal_reveal_offset(100., 400., 450., 850., 0., 500., 8.),
            -350.0
        );
        // Non-overflowing strip always stays at 0.
        assert_eq!(
            horizontal_reveal_offset(100., 400., 100., 200., -20., 0., 8.),
            0.0
        );
    }

    #[gpui::test]
    fn reveal_horizontal_tab_scrolls_active_tab_into_view_on_strip(cx: &mut TestAppContext) {
        struct StripHarness {
            scroll: ScrollHandle,
            active: usize,
            count: usize,
            revealed: Option<(usize, usize, i32)>,
        }

        impl Render for StripHarness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let active = self.active;
                let count = self.count;
                div()
                    .w(px(300.))
                    .h(px(40.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .on_children_prepainted(cx.processor(move |this, _, window, cx| {
                        let viewport_px = f32::from(this.scroll.bounds().size.width).round() as i32;
                        let key = (active, count, viewport_px);
                        if this.revealed != Some(key)
                            && let Some(changed) = reveal_horizontal_tab(&this.scroll, active)
                        {
                            this.revealed = Some(key);
                            if changed {
                                let view = cx.entity_id();
                                window.on_next_frame(move |_, cx| cx.notify(view));
                            }
                        }
                    }))
                    .child(
                        div().relative().min_w_0().flex_shrink(1.).child(
                            BaseTabs::new("test-tab-strip")
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .w_full()
                                .min_w_0()
                                .overflow_x_scroll()
                                .track_scroll(&self.scroll)
                                .children((0..self.count).map(|ix| {
                                    div()
                                        .id(SharedString::from(format!("tab-{ix}")))
                                        .w(px(90.))
                                        .h(px(28.))
                                        .flex_shrink_0()
                                })),
                        ),
                    )
            }
        }

        let (view, cx) = cx.add_window_view(|_, _| StripHarness {
            scroll: ScrollHandle::new(),
            active: 9,
            count: 10,
            revealed: None,
        });

        let assert_active_visible = |cx: &mut gpui::VisualTestContext, expected_active: usize| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            let (viewport, child, offset_x) = view.read_with(cx, |this, _| {
                (
                    this.scroll.bounds(),
                    this.scroll
                        .bounds_for_item(expected_active)
                        .expect("active tab bounds"),
                    this.scroll.offset().x,
                )
            });
            let vis_left = f32::from(child.left() + offset_x);
            let vis_right = f32::from(child.right() + offset_x);
            assert!(
                vis_left >= f32::from(viewport.left()) - 0.5
                    && vis_right <= f32::from(viewport.right()) + 0.5,
                "tab {expected_active} [{vis_left}..{vis_right}] should be inside [{:?}..{:?}] (offset_x={offset_x:?})",
                viewport.left(),
                viewport.right()
            );
        };

        // Initial mount with last tab active scrolls all the way right.
        assert_active_visible(cx, 9);
        assert!(f32::from(view.read_with(cx, |this, _| this.scroll.offset().x)) < -500.0);

        // Switching back to tab 0 scrolls back to left edge.
        view.update(cx, |this, cx| {
            this.active = 0;
            cx.notify();
        });
        assert_active_visible(cx, 0);
        assert_eq!(
            f32::from(view.read_with(cx, |this, _| this.scroll.offset().x)),
            0.0
        );

        // Appending and activating a new tab 10 reveals the new rightmost tab.
        view.update(cx, |this, cx| {
            this.count = 11;
            this.active = 10;
            cx.notify();
        });
        assert_active_visible(cx, 10);
    }

    #[gpui::test]
    fn padded_inner_child_keeps_scrollbar_clear_of_content_and_preserves_bottom_padding(
        cx: &mut TestAppContext,
    ) {
        use std::{cell::RefCell, rc::Rc};

        struct PanelHarness {
            scroll: ScrollHandle,
            content_right: Rc<RefCell<f32>>,
        }

        impl Render for PanelHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let content_right = self.content_right.clone();
                let body = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .px_3p5()
                    .pt_3()
                    .pb_3p5()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(first) = bounds.first() {
                            *content_right.borrow_mut() = f32::from(first.right());
                        }
                    })
                    .child(div().w_full().h(px(300.)));

                div().w(px(312.)).child(
                    super::VerticalScroll::new(
                        div()
                            .id("quota-like-scroll")
                            .flex()
                            .flex_col()
                            .w_full()
                            .child(body),
                    )
                    .track_scroll(&self.scroll)
                    .w_full()
                    .max_h(px(200.))
                    .scrollbar(),
                )
            }
        }

        let content_right = Rc::new(RefCell::new(0.0));
        let (view, cx) = cx.add_window_view({
            let content_right = content_right.clone();
            move |_, _| PanelHarness {
                scroll: ScrollHandle::new(),
                content_right,
            }
        });
        cx.run_until_parked();

        let (viewport, max_y) = view.read_with(cx, |this, _| {
            (this.scroll.bounds(), f32::from(this.scroll.max_offset().y))
        });
        // Scroll viewport spans the full 312px popover width so the overlay
        // scrollbar hugs the outer edge, while inner content stays inset 14px.
        assert!((f32::from(viewport.size.width) - 312.0).abs() < 0.5);
        assert!(
            (f32::from(viewport.right()) - *content_right.borrow() - 14.0).abs() < 0.5,
            "content right {} should stay 14px clear of viewport right {:?}",
            *content_right.borrow(),
            viewport.right()
        );
        // 300px item + 12px top padding + 14px bottom padding - 200px viewport = 126px.
        assert!(
            (max_y - 126.0).abs() < 0.5,
            "expected max_offset.y ≈ 126 (including bottom padding), got {max_y}"
        );
    }
}
