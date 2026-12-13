use super::*;
use gpui::component::scroll::ScrollableElement;

/// Smooth scrim curve with zero first and second derivative at `t = 0` and
/// complete coverage at `t = 1`. Used by text fades that dim glyphs directly.
pub(super) fn ease_scrim(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    let s = t * t * (3. - 2. * t);
    s * s.sqrt()
}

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

#[cfg(test)]
mod tests {
    use super::{ease_scrim, should_stop_vertical_scroll};

    #[test]
    fn ease_scrim_is_smooth_monotonic_and_covers_edges() {
        assert_eq!(ease_scrim(-0.5), 0.0);
        assert_eq!(ease_scrim(0.0), 0.0);
        assert_eq!(ease_scrim(1.0), 1.0);
        let mut prev = 0.0;
        for step in 1..=16 {
            let value = ease_scrim(step as f32 / 16.0);
            assert!(value > prev);
            prev = value;
        }
    }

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
}
