use super::*;
use crate::memory::{MemoryEntry, MemoryScope};
use gpui::assets::IconName as Asset;
use gpui::base::motion::{Spring, spring};
use std::collections::HashMap;

const SORT_SPRING: Spring = Spring::new(Duration::from_millis(220)).with_epsilon(0.25);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SortAxis {
    #[default]
    Vertical,
    Horizontal,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum SortListId {
    Projects,
    Workspaces(usize),
    Bots,
    #[allow(dead_code)]
    Groups,
    QueuedMessages(Uuid),
    ScratchNotes(String),
    GroupMembers,
    FilePreviews,
    TerminalTabs(PathBuf),
    BrowserTabs(browser_pane::BrowserScopeKey),
    MemoryEntries(MemoryScope),
}

#[derive(Clone, Default)]
struct ListGeometry {
    axis: SortAxis,
    item_bounds: Vec<Bounds<Pixels>>,
}

#[derive(Clone, Debug)]
struct ActiveSort {
    session_id: u64,
    list: SortListId,
    axis: SortAxis,
    from: usize,
    target: usize,
    item_bounds: Vec<Bounds<Pixels>>,
}

impl ActiveSort {
    fn axis_start(&self, b: Bounds<Pixels>) -> f32 {
        match self.axis {
            SortAxis::Vertical => f32::from(b.origin.y),
            SortAxis::Horizontal => f32::from(b.origin.x),
        }
    }

    fn axis_extent(&self, b: Bounds<Pixels>) -> f32 {
        match self.axis {
            SortAxis::Vertical => f32::from(b.size.height),
            SortAxis::Horizontal => f32::from(b.size.width),
        }
    }

    fn axis_mid(&self, b: Bounds<Pixels>) -> f32 {
        self.axis_start(b) + self.axis_extent(b) * 0.5
    }

    fn cursor_coord(&self, pos: Point<Pixels>) -> f32 {
        match self.axis {
            SortAxis::Vertical => f32::from(pos.y),
            SortAxis::Horizontal => f32::from(pos.x),
        }
    }

    fn pitch(&self, index: usize) -> f32 {
        let len = self.item_bounds.len();
        if index >= len {
            return 0.0;
        }
        if index + 1 < len {
            (self.axis_start(self.item_bounds[index + 1])
                - self.axis_start(self.item_bounds[index]))
            .max(0.0)
        } else if len >= 2 {
            let prev = self.item_bounds[len - 2];
            let last = self.item_bounds[len - 1];
            let gap =
                (self.axis_start(last) - (self.axis_start(prev) + self.axis_extent(prev))).max(0.0);
            self.axis_extent(last) + gap
        } else {
            self.axis_extent(self.item_bounds[index])
        }
    }

    fn resolve_target(&self, pos: Point<Pixels>) -> usize {
        let len = self.item_bounds.len();
        if len <= 1 || self.from >= len {
            return self.from.min(len.saturating_sub(1));
        }
        let cursor = self.cursor_coord(pos);
        let mut target = self.from;
        while target + 1 < len && cursor >= self.axis_mid(self.item_bounds[target + 1]) {
            target += 1;
        }
        while target > 0 && cursor <= self.axis_mid(self.item_bounds[target - 1]) {
            target -= 1;
        }
        target
    }

    fn item_offset(&self, index: usize) -> f32 {
        let len = self.item_bounds.len();
        if len <= 1
            || self.from >= len
            || self.target >= len
            || index >= len
            || self.from == self.target
        {
            return 0.0;
        }
        let dragged_pitch = self.pitch(self.from);
        if index == self.from {
            if self.from < self.target {
                ((self.from + 1)..=self.target).map(|j| self.pitch(j)).sum()
            } else {
                -((self.target..self.from).map(|j| self.pitch(j)).sum::<f32>())
            }
        } else if self.from < self.target && index > self.from && index <= self.target {
            -dragged_pitch
        } else if self.from > self.target && index >= self.target && index < self.from {
            dragged_pitch
        } else {
            0.0
        }
    }
}

#[derive(Default)]
struct SortRuntime {
    next_session_id: u64,
    layouts: HashMap<SortListId, ListGeometry>,
    active: Option<ActiveSort>,
}

impl Global for SortRuntime {}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SlotMotion {
    pub axis: SortAxis,
    pub offset: f32,
    pub is_dragged: bool,
    pub active: bool,
}

impl SlotMotion {
    pub(super) fn apply<E: Styled>(self, el: E) -> E {
        if !self.active || self.offset.abs() < 0.05 {
            return el;
        }
        match self.axis {
            SortAxis::Vertical => el.relative().top(px(self.offset)),
            SortAxis::Horizontal => el.relative().left(px(self.offset)),
        }
    }
}

pub(super) fn record_layout(
    list: SortListId,
    axis: SortAxis,
    bounds: Vec<Bounds<Pixels>>,
    cx: &mut App,
) {
    let has_drag = cx.has_active_drag();
    let rt = cx.default_global::<SortRuntime>();
    if !has_drag {
        rt.active = None;
    }
    if rt.active.as_ref().is_some_and(|active| active.list == list) {
        return;
    }
    rt.layouts.insert(
        list,
        ListGeometry {
            axis,
            item_bounds: bounds,
        },
    );
}

/// Records child bounds from a `ScrollHandle` tracked on the list container.
/// GPUI's `Div::prepaint` populates `scroll.bounds_for_item(i)` instead of
/// forwarding `children_bounds` to `on_children_prepainted` when `track_scroll`
/// is attached, and applies `scroll.offset()` when painting children.
pub(super) fn record_scroll_layout(
    list: SortListId,
    axis: SortAxis,
    scroll: &ScrollHandle,
    count: usize,
    cx: &mut App,
) {
    let offset = scroll.offset();
    let bounds: Vec<Bounds<Pixels>> = (0..count)
        .filter_map(|i| scroll.bounds_for_item(i))
        .map(|mut b| {
            b.origin += offset;
            b
        })
        .collect();
    record_layout(list, axis, bounds, cx);
}

pub(super) fn begin_drag(
    list: SortListId,
    axis: SortAxis,
    from: usize,
    cx: &mut App,
) -> Option<gpui::Size<Pixels>> {
    let rt = cx.default_global::<SortRuntime>();
    rt.next_session_id = rt.next_session_id.wrapping_add(1).max(1);
    let session_id = rt.next_session_id;
    let item_bounds = rt
        .layouts
        .get(&list)
        .filter(|g| g.axis == axis)
        .map(|g| g.item_bounds.clone())
        .unwrap_or_default();
    let size = item_bounds.get(from).map(|b| b.size);
    rt.active = Some(ActiveSort {
        session_id,
        list,
        axis,
        from,
        target: from,
        item_bounds,
    });
    size
}

pub(super) fn update_pointer(
    list: &SortListId,
    pos: Point<Pixels>,
    horizontal_bounds: Option<Bounds<Pixels>>,
    cx: &mut App,
) -> bool {
    let rt = cx.default_global::<SortRuntime>();
    let Some(active) = rt.active.as_mut().filter(|a| &a.list == list) else {
        return false;
    };
    let next = if let Some(bounds) = horizontal_bounds
        && (pos.x < bounds.origin.x || pos.x > bounds.origin.x + bounds.size.width)
    {
        active.from
    } else {
        active.resolve_target(pos)
    };
    if next != active.target {
        active.target = next;
        true
    } else {
        false
    }
}

pub(super) fn take_drop(list: &SortListId, cx: &mut App) -> Option<(usize, usize)> {
    let rt = cx.default_global::<SortRuntime>();
    if rt.active.as_ref().is_some_and(|a| &a.list == list) {
        let active = rt.active.take().unwrap();
        Some((active.from, active.target))
    } else {
        None
    }
}

pub(super) fn clear_active(cx: &mut App) {
    cx.default_global::<SortRuntime>().active = None;
}

pub(super) fn slot_motion(
    list: &SortListId,
    index: usize,
    window: &mut Window,
    cx: &mut App,
) -> SlotMotion {
    let has_drag = cx.has_active_drag();
    let active_snapshot = {
        let rt = cx.default_global::<SortRuntime>();
        if !has_drag {
            rt.active = None;
        }
        rt.active
            .as_ref()
            .filter(|a| &a.list == list)
            .map(|a| (a.session_id, a.axis, a.from, a.item_offset(index)))
    };
    let Some((session_id, axis, from, target_offset)) = active_snapshot else {
        return SlotMotion::default();
    };
    let animated = spring(
        SharedString::from(format!("drag-sort-{session_id}-{index}")),
        target_offset,
        SORT_SPRING,
        window,
        cx,
    );
    SlotMotion {
        axis,
        offset: animated,
        is_dragged: index == from,
        active: true,
    }
}

/// Renders a sleek dashed drop-well placeholder inside the dragged slot while
/// hiding the original content (preserving its exact intrinsic dimensions).
pub(super) fn wrap_animated_slot(
    inner: impl IntoElement,
    motion: SlotMotion,
    radius: Pixels,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let content = div()
        .w_full()
        .min_w_0()
        .when(motion.is_dragged, |d| d.opacity(0.))
        .child(inner);
    motion.apply(
        div()
            .relative()
            .w_full()
            .min_w_0()
            .child(content)
            .when(motion.is_dragged, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(radius)
                        .bg(theme.ring.opacity(0.08))
                        .border_1()
                        .border_dashed()
                        .border_color(theme.ring.opacity(0.45)),
                )
            }),
    )
}

/// Horizontal tab variant of `wrap_animated_slot` (does not force `w_full()`).
pub(super) fn wrap_animated_tab(
    inner: impl IntoElement,
    motion: SlotMotion,
    radius: Pixels,
    flex_fill: bool,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let content = div()
        .min_w_0()
        .when(flex_fill, |d| d.w_full())
        .when(motion.is_dragged, |d| d.opacity(0.))
        .child(inner);
    motion.apply(
        div()
            .relative()
            .min_w_0()
            .when(flex_fill, |d| d.flex_1())
            .when(!flex_fill, |d| d.flex_shrink_0())
            .child(content)
            .when(motion.is_dragged, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(radius)
                        .bg(theme.ring.opacity(0.09))
                        .border_1()
                        .border_dashed()
                        .border_color(theme.ring.opacity(0.45)),
                )
            }),
    )
}

pub(super) fn scope_drop_style(style: StyleRefinement, cx: &App) -> StyleRefinement {
    let accent = cx.theme().ring;
    style.border_color(accent).bg(accent.opacity(0.16))
}

pub(super) fn drag_grip(color: Hsla) -> Div {
    let dot = || div().size(px(2.)).rounded_full().bg(color);
    col()
        .flex_shrink_0()
        .gap(px(2.))
        .px(px(1.))
        .child(row().gap(px(2.)).child(dot()).child(dot()))
        .child(row().gap(px(2.)).child(dot()).child(dot()))
        .child(row().gap(px(2.)).child(dot()).child(dot()))
}

#[derive(Clone)]
pub(super) enum GhostIcon {
    Asset(Asset),
    Agent(Agent),
    BotAvatar(crate::store::BotAvatar),
    StatusDot(bool),
}

#[derive(Clone)]
pub(super) struct GhostSpec {
    pub label: SharedString,
    pub subtitle: Option<SharedString>,
    pub icon: GhostIcon,
    pub icon_color: Option<Hsla>,
    pub size: Option<gpui::Size<Pixels>>,
    pub max_height: Option<Pixels>,
    pub radius: Pixels,
    pub compact: bool,
    pub frosted: bool,
}

pub(super) struct DragGhost {
    spec: GhostSpec,
}

impl DragGhost {
    pub(super) fn spawn(spec: GhostSpec, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self { spec })
    }
}

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.spec.frosted, cx);
        let icon_color = self.spec.icon_color.unwrap_or(theme.ring);
        let icon_size = if self.spec.compact { px(13.) } else { px(15.) };

        let icon_el: AnyElement = match &self.spec.icon {
            GhostIcon::Asset(asset) => Icon::new(*asset)
                .with_size(icon_size)
                .text_color(icon_color)
                .flex_shrink_0()
                .into_any_element(),
            GhostIcon::Agent(agent) => agent_icon(*agent, cx)
                .with_size(icon_size)
                .flex_shrink_0()
                .into_any_element(),
            GhostIcon::BotAvatar(avatar) => super::bots::bot_pixel_avatar(
                *avatar,
                if self.spec.compact { px(14.) } else { px(16.) },
                px(if self.spec.compact { 4. } else { 5. }),
            )
            .into_any_element(),
            GhostIcon::StatusDot(running) => dot(*running, cx).into_any_element(),
        };

        let bg = if self.spec.frosted {
            theme
                .popover
                .blend(surfaces.tint.opacity(0.45))
                .opacity(0.96)
        } else {
            surfaces.card.blend(surfaces.tint.opacity(0.35))
        };

        let mut card = row()
            .items_center()
            .gap(if self.spec.compact { px(6.) } else { px(8.) })
            .px(if self.spec.compact { px(10.) } else { px(12.) })
            .py(if self.spec.compact { px(4.) } else { px(6.) })
            .rounded(self.spec.radius)
            .bg(bg)
            .border_1()
            .border_color(surfaces.accent_edge.opacity(0.95))
            .shadow(Surfaces::pane_shadow(cx))
            .text_color(theme.foreground);

        if let Some(size) = self.spec.size {
            let h = self
                .spec
                .max_height
                .map_or(size.height, |max_h| size.height.min(max_h));
            card = card.w(size.width.max(px(72.))).h(h.max(px(26.)));
        } else {
            card = card.max_w(px(240.));
        }

        card = card.child(icon_el);

        if let Some(sub) = &self.spec.subtitle {
            card.child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.spec.label.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(surfaces.sub)
                            .child(sub.clone()),
                    ),
            )
        } else {
            card.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(self.spec.compact, |d| d.text_xs())
                    .when(!self.spec.compact, |d| d.text_sm())
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.spec.label.clone()),
            )
        }
    }
}

#[derive(Clone)]
pub(super) struct DragProject {
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragWorkspace {
    pub project: usize,
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragBot {
    pub slot: usize,
    pub spec: GhostSpec,
}

#[allow(dead_code)]
#[derive(Clone)]
pub(super) struct DragGroup {
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragGroupMember {
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragQueuedMessage {
    pub generation: Uuid,
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragScratchNote {
    pub scope: String,
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragPreviewTab {
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragTerminalTab {
    pub dir: PathBuf,
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragBrowserTab {
    pub scope: browser_pane::BrowserScopeKey,
    pub slot: usize,
    pub spec: GhostSpec,
}

#[derive(Clone)]
pub(super) struct DragMemoryEntry {
    pub scope: MemoryScope,
    pub entry: MemoryEntry,
    pub slot: usize,
    pub spec: GhostSpec,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bounds(rects: &[(f32, f32, f32, f32)]) -> Vec<Bounds<Pixels>> {
        rects
            .iter()
            .map(|&(x, y, w, h)| Bounds::new(point(px(x), px(y)), size(px(w), px(h))))
            .collect()
    }

    #[::core::prelude::v1::test]
    fn variable_height_vertical_offsets_and_midpoint_resolution_are_exact() {
        // Items: 0: y=0..40 (mid 20), 1: y=44..244 (mid 144), 2: y=248..308 (mid 278), gap=4
        let bounds = make_bounds(&[
            (0., 0., 200., 40.),
            (0., 44., 200., 200.),
            (0., 248., 200., 60.),
        ]);
        let mut active = ActiveSort {
            session_id: 1,
            list: SortListId::Projects,
            axis: SortAxis::Vertical,
            from: 0,
            target: 0,
            item_bounds: bounds,
        };

        // Cursor above item 1 midpoint (144) stays at 0
        assert_eq!(active.resolve_target(point(px(50.), px(100.))), 0);
        // Crossing item 1 midpoint moves target to 1
        assert_eq!(active.resolve_target(point(px(50.), px(145.))), 1);
        // Crossing item 2 midpoint moves target to 2
        assert_eq!(active.resolve_target(point(px(50.), px(280.))), 2);

        active.target = 2;
        // Placeholder (0) shifts down by pitch(1)+pitch(2) = 204 + 64 = 268
        assert!((active.item_offset(0) - 268.0).abs() < 0.01);
        // Displaced items (1, 2) shift up by -pitch(0) = -44
        assert!((active.item_offset(1) + 44.0).abs() < 0.01);
        assert!((active.item_offset(2) + 44.0).abs() < 0.01);

        // Now drag item 2 (height 60, pitch 64) upward to 0
        active.from = 2;
        active.target = 0;
        assert_eq!(active.resolve_target(point(px(50.), px(19.))), 0);
        assert_eq!(active.resolve_target(point(px(50.), px(140.))), 1);
        assert_eq!(active.resolve_target(point(px(50.), px(200.))), 2);
        // Placeholder (2) shifts up by -(pitch(0)+pitch(1)) = -(44+204) = -248
        assert!((active.item_offset(2) + 248.0).abs() < 0.01);
        // Displaced items (0, 1) shift down by +pitch(2) = +64
        assert!((active.item_offset(0) - 64.0).abs() < 0.01);
        assert!((active.item_offset(1) - 64.0).abs() < 0.01);
    }

    #[::core::prelude::v1::test]
    fn variable_width_horizontal_tabs_offsets_are_exact() {
        // Tabs: 0: x=0..80 (mid 40), 1: x=84..204 (mid 144), 2: x=208..308 (mid 258), gap=4
        let bounds = make_bounds(&[
            (0., 0., 80., 32.),
            (84., 0., 120., 32.),
            (208., 0., 100., 32.),
        ]);
        let active = ActiveSort {
            session_id: 2,
            list: SortListId::FilePreviews,
            axis: SortAxis::Horizontal,
            from: 0,
            target: 1,
            item_bounds: bounds,
        };
        assert!((active.item_offset(0) - 124.0).abs() < 0.01);
        assert!((active.item_offset(1) + 84.0).abs() < 0.01);
        assert!((active.item_offset(2) - 0.0).abs() < 0.01);
    }
}
