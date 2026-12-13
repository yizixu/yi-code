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

impl RenderOnce for VerticalScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = Element::id(&self.content).expect("滚动区域需要元素 ID");
        let handle = self.handle.unwrap_or_else(|| {
            window
                .use_keyed_state((id, "scroll-handle"), cx, |_, _| ScrollHandle::new())
                .read(cx)
                .clone()
        });
        col()
            .relative()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .refine_style(&self.style)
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
    use super::ease_scrim;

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
}
