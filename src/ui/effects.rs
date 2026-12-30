//! Small decorative motion effects shared across the workbench.
//!
//! Every effect is built on GPUI's own animation primitives, so all of them
//! automatically honour `App::reduce_motion` (oneshot effects jump to their
//! end state, looping ones freeze on their first frame).

use super::*;
use image::{Frame, RgbaImage};
use std::time::Instant;

/// How long a freshly appended transcript row takes to settle into place.
const ENTER_DURATION: Duration = Duration::from_millis(320);
/// A row only plays its entrance when it is first painted this soon after it
/// was appended, so rows scrolled back into view never re-animate.
const ENTER_WINDOW: Duration = Duration::from_millis(450);
/// How far (in px) an entering row rises from.
const ENTER_RISE: f32 = 10.;
/// How long "fresh" markers are kept before being pruned.
pub(super) const FRESH_TTL: Duration = Duration::from_secs(3);

pub(super) fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

/// Fades a freshly appended element in while it rises a few pixels.
///
/// `appended_at` is when the underlying content was appended; `None` (or an
/// element first painted long after that) renders untouched. Give the plain
/// row the same id as the animation so its children retain their element state
/// without scheduling 320ms of empty frames when scrolling through history.
pub(super) fn enter_rise(
    el: Div,
    id: impl Into<ElementId>,
    appended_at: Option<Instant>,
) -> AnyElement {
    let Some(appended_at) = appended_at.filter(|at| at.elapsed() <= ENTER_WINDOW + ENTER_DURATION)
    else {
        return el.id(id).into_any_element();
    };
    el.with_animation(id, Animation::new(ENTER_DURATION), move |el, t| {
        if t >= 1. {
            return el;
        }
        // The animation clock starts on first paint; recover that instant to
        // decide (consistently for every frame) whether this paint is "live".
        let started = Instant::now()
            .checked_sub(ENTER_DURATION.mul_f32(t))
            .unwrap_or(appended_at);
        if started.saturating_duration_since(appended_at) > ENTER_WINDOW {
            return el;
        }
        rise_frame(el, t)
    })
    .into_any_element()
}

/// Same as [`enter_rise`], but always plays when the element is mounted.
pub(super) fn rise_in<E>(el: E, id: impl Into<ElementId>) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(id, Animation::new(ENTER_DURATION), rise_frame)
}

fn rise_frame<E: Styled>(el: E, t: f32) -> E {
    if t >= 1. {
        return el;
    }
    let ease = ease_out_cubic(t);
    el.top(px(ENTER_RISE * (1. - ease))).opacity(ease)
}

/// A short opacity fade played whenever the element (identified by `id`) mounts.
pub(super) fn fade_in<E>(el: E, id: impl Into<ElementId>, duration: Duration) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(id, Animation::new(duration), |el, t| {
        if t >= 1. {
            el
        } else {
            el.opacity(ease_out_cubic(t))
        }
    })
}

struct MountClock(Instant);

/// Eased `0 → 1` progress since the first frame `id` was rendered, for fading
/// something in from nothing without wrapping it in an id'd element.
///
/// The clock lives in keyed window state, so it restarts whenever the caller
/// stops rendering it for a frame (e.g. while hidden, or after a session switch
/// when the id changes). Honours `reduce_motion` by returning `1` immediately.
pub(super) fn mount_fade(
    id: impl Into<ElementId>,
    duration: Duration,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let clock = window.use_keyed_state(id, cx, |_, _| MountClock(Instant::now()));
    if cx.reduce_motion() || duration.is_zero() {
        return 1.;
    }
    let t = clock.read(cx).0.elapsed().as_secs_f32() / duration.as_secs_f32();
    if t >= 1. {
        return 1.;
    }
    window.request_animation_frame();
    // Smoothstep: starts and ends gently, so the reveal never "pops".
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Keep long-running indicators on the same cadence so their redraws can coalesce.
fn looping_animation(period_ms: u64) -> Animation {
    Animation::new(Duration::from_millis(period_ms))
        .repeat_synced()
        .with_max_fps(24.)
}

pub(super) fn running_icon(size: Pixels, color: Hsla) -> AnyElement {
    Icon::new(gpui::assets::IconName::LoaderCircle)
        .with_size(size)
        .text_color(color)
        .with_animation(
            "running-icon",
            looping_animation(800).with_easing(ease_in_out),
            |icon, t| icon.rotate(percentage(t)),
        )
        .into_any_element()
}

/// A slow, synced "breathing" opacity loop for live status text.
pub(super) fn breathe<E>(el: E, id: impl Into<ElementId>, min: f32) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(
        id,
        looping_animation(2200).with_easing(pulsating_between(min, 1.)),
        |el, alpha| el.opacity(alpha),
    )
}

/// A luminous comet that orbits seamlessly along the rounded border of its
/// parent container, used to signal that an agent is still working.
///
/// Mount this as a sibling *after* the bordered element (inside a shared
/// `relative()` wrapper) with `.rounded(radius)` matching the element's corner
/// radius so it paints directly over the 1px border without clipping corners.
pub(super) fn border_comet(
    id: impl Into<ElementId>,
    color: Hsla,
    radius: Pixels,
    intensity: f32,
    dark: bool,
) -> AnimationElement<Div> {
    let intensity = intensity.clamp(0., 1.);
    div()
        .absolute()
        .inset_0()
        .with_animation(id, looping_animation(3200), move |el, t| {
            el.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        if cx.reduce_motion() || intensity <= 0.001 {
                            return;
                        }
                        paint_border_comet(bounds, t, color, radius, intensity, dark, window);
                    },
                )
                .size_full(),
            )
        })
}

/// Centerline geometry of a 1px rounded-rectangle border, parameterized by
/// clockwise arc length starting at the left end of the top straight edge.
struct RoundedPerimeter {
    x_min: f32,
    x_max: f32,
    y_min: f32,
    y_max: f32,
    r: f32,
    sw: f32,
    sh: f32,
    arc: f32,
    total: f32,
}

impl RoundedPerimeter {
    fn from_bounds(bounds: Bounds<Pixels>, outer_radius: Pixels) -> Option<Self> {
        let x0 = f32::from(bounds.origin.x);
        let y0 = f32::from(bounds.origin.y);
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if w < 4. || h < 4. {
            return None;
        }
        // GPUI paints `border_1()` inward from `bounds`, so its centerline sits
        // 0.5px inside each edge with corner radius `r_outer - 0.5`.
        let inset = 0.5;
        let x_min = x0 + inset;
        let x_max = x0 + w - inset;
        let y_min = y0 + inset;
        let y_max = y0 + h - inset;
        let rw = x_max - x_min;
        let rh = y_max - y_min;
        let r_outer = f32::from(outer_radius).clamp(0., (w * 0.5).min(h * 0.5));
        let r = (r_outer - inset).clamp(0., (rw * 0.5).min(rh * 0.5));
        let sw = (rw - 2. * r).max(0.);
        let sh = (rh - 2. * r).max(0.);
        let arc = std::f32::consts::FRAC_PI_2 * r;
        let total = 2. * sw + 2. * sh + 4. * arc;
        if total <= 1. {
            return None;
        }
        Some(Self {
            x_min,
            x_max,
            y_min,
            y_max,
            r,
            sw,
            sh,
            arc,
            total,
        })
    }

    /// Samples the centerline point and outward unit normal at arc length `s`.
    fn sample(&self, s: f32) -> (Point<Pixels>, (f32, f32)) {
        use std::f32::consts::{FRAC_PI_2, PI};
        let mut s = s.rem_euclid(self.total);
        let r = self.r;

        // 1. Top straight edge (left -> right)
        if s < self.sw {
            return (point(px(self.x_min + r + s), px(self.y_min)), (0., -1.));
        }
        s -= self.sw;

        // 2. Top-right corner (-pi/2 -> 0)
        if s < self.arc && r > 0. {
            let a = -FRAC_PI_2 + s / r;
            let (sa, ca) = a.sin_cos();
            return (
                point(px(self.x_max - r + r * ca), px(self.y_min + r + r * sa)),
                (ca, sa),
            );
        }
        s -= self.arc;

        // 3. Right straight edge (top -> bottom)
        if s < self.sh {
            return (point(px(self.x_max), px(self.y_min + r + s)), (1., 0.));
        }
        s -= self.sh;

        // 4. Bottom-right corner (0 -> pi/2)
        if s < self.arc && r > 0. {
            let a = s / r;
            let (sa, ca) = a.sin_cos();
            return (
                point(px(self.x_max - r + r * ca), px(self.y_max - r + r * sa)),
                (ca, sa),
            );
        }
        s -= self.arc;

        // 5. Bottom straight edge (right -> left)
        if s < self.sw {
            return (point(px(self.x_max - r - s), px(self.y_max)), (0., 1.));
        }
        s -= self.sw;

        // 6. Bottom-left corner (pi/2 -> pi)
        if s < self.arc && r > 0. {
            let a = FRAC_PI_2 + s / r;
            let (sa, ca) = a.sin_cos();
            return (
                point(px(self.x_min + r + r * ca), px(self.y_max - r + r * sa)),
                (ca, sa),
            );
        }
        s -= self.arc;

        // 7. Left straight edge (bottom -> top)
        if s < self.sh {
            return (point(px(self.x_min), px(self.y_max - r - s)), (-1., 0.));
        }
        s -= self.sh;

        // 8. Top-left corner (pi -> 3pi/2)
        if r > 0. {
            let a = PI + (s / r).min(FRAC_PI_2);
            let (sa, ca) = a.sin_cos();
            return (
                point(px(self.x_min + r + r * ca), px(self.y_min + r + r * sa)),
                (ca, sa),
            );
        }
        (point(px(self.x_min), px(self.y_min)), (0., -1.))
    }

    /// Returns `(is_arc, dist_to_next_junction)` for arc-length coordinate `s`.
    fn segment_info(&self, s: f32) -> (bool, f32) {
        let s = s.rem_euclid(self.total);
        let bounds = [
            (false, self.sw),
            (true, self.arc),
            (false, self.sh),
            (true, self.arc),
            (false, self.sw),
            (true, self.arc),
            (false, self.sh),
            (true, self.arc),
        ];
        let mut rem = s;
        for (is_arc, len) in bounds {
            if len > 0. && rem < len {
                return (is_arc, (len - rem).max(1e-3));
            }
            rem -= len;
        }
        (false, self.total.max(1e-3))
    }

    /// Adaptively samples `[tail, tail + beam_len]`: fine ~1.4px steps around
    /// rounded corners (sub-0.02px chord error) and ~9px steps along straight
    /// edges, landing cleanly on every straight-to-arc junction.
    fn sample_beam(&self, tail: f32, beam_len: f32) -> Vec<(Point<Pixels>, (f32, f32), f32)> {
        const ARC_STEP_PX: f32 = 1.4;
        const STRAIGHT_STEP_PX: f32 = 9.0;
        let mut samples = Vec::with_capacity(80);
        let mut offset = 0.0_f32;
        loop {
            let u = (offset / beam_len).clamp(0., 1.);
            let (pt, norm) = self.sample(tail + offset);
            samples.push((pt, norm, comet_profile(u)));
            let remaining = beam_len - offset;
            if remaining <= 1e-3 {
                break;
            }
            let (is_arc, to_junction) = self.segment_info(tail + offset);
            let max_step = if is_arc {
                ARC_STEP_PX
            } else {
                STRAIGHT_STEP_PX
            };
            // Avoid tiny sliver steps right before a junction.
            let step = if to_junction <= max_step * 1.25 {
                to_junction
            } else {
                max_step
            };
            offset = (offset + step.min(remaining)).min(beam_len);
        }
        samples
    }
}

/// Smooth bell-shaped intensity profile for the comet along `u in [0, 1]`
/// (`0` = trailing tail, `1` = leading tip). Both endpoints vanish with zero
/// slope so neither side ever shows a hard edge against the border.
fn comet_profile(u: f32) -> f32 {
    let u = u.clamp(0., 1.);
    if u <= 0. || u >= 1. {
        return 0.;
    }
    let skewed = u.powf(1.45);
    (std::f32::consts::PI * skewed).sin().max(0.).powf(2.4)
}

fn paint_border_comet(
    bounds: Bounds<Pixels>,
    phase: f32,
    color: Hsla,
    radius: Pixels,
    intensity: f32,
    dark: bool,
    window: &mut Window,
) {
    let Some(perimeter) = RoundedPerimeter::from_bounds(bounds, radius) else {
        return;
    };
    let beam_len = (perimeter.total * 0.30)
        .clamp(150., 360.)
        .min(perimeter.total * 0.85);
    let head = phase.rem_euclid(1.) * perimeter.total;
    let tail = head - beam_len;

    // Sample centerline positions, outward normals, and smooth profile once
    // with dense curvature-aware subdivision on rounded corners.
    let samples = perimeter.sample_beam(tail, beam_len);

    let max_hw = (f32::from(bounds.size.width).min(f32::from(bounds.size.height)) * 0.2).max(1.);
    let core_color = if dark {
        Hsla {
            h: (color.h + 0.03).rem_euclid(1.),
            s: (color.s * 0.72).clamp(0., 1.),
            l: color.l.max(0.86),
            a: color.a,
        }
    } else {
        Hsla {
            h: (color.h + 0.03).rem_euclid(1.),
            s: (color.s * 0.85).clamp(0., 1.),
            l: (color.l + 0.24).min(0.92),
            a: color.a,
        }
    };

    // 1. Wide feathered outer bloom
    paint_comet_layer(
        &samples,
        color,
        if dark { 0.09 } else { 0.06 } * intensity,
        0.7,
        3.2_f32.min(max_hw),
        1.1,
        window,
    );
    // 2. Soft outer ambient glow
    paint_comet_layer(
        &samples,
        color,
        if dark { 0.16 } else { 0.12 } * intensity,
        0.55,
        2.0_f32.min(max_hw),
        1.0,
        window,
    );
    // 3. Mid glow bridging the halo into the 1px border
    paint_comet_layer(
        &samples,
        color,
        if dark { 0.26 } else { 0.22 } * intensity,
        0.5,
        1.25_f32.min(max_hw),
        1.0,
        window,
    );
    // 4. Border-hugging primary beam (tapers to exact 1px border width at ends)
    paint_comet_layer(
        &samples,
        color,
        0.88 * intensity,
        0.48,
        0.72_f32.min(max_hw),
        1.0,
        window,
    );
    // 5. Luminous core highlight (stays visible even on an already-focused ring border)
    paint_comet_layer(
        &samples,
        core_color,
        if dark { 0.68 } else { 0.56 } * intensity,
        0.40,
        0.54_f32.min(max_hw),
        2.1,
        window,
    );
}

fn paint_comet_layer(
    samples: &[(Point<Pixels>, (f32, f32), f32)],
    color: Hsla,
    alpha_scale: f32,
    min_hw: f32,
    max_hw: f32,
    gamma: f32,
    window: &mut Window,
) {
    for pair in samples.windows(2) {
        let (p0, n0, w0) = pair[0];
        let (p1, n1, w1) = pair[1];
        let w_mid = 0.5 * (w0 + w1);
        let alpha = w_mid.powf(gamma) * alpha_scale;
        if alpha <= 0.003 {
            continue;
        }
        let hw0 = min_hw + (max_hw - min_hw) * w0;
        let hw1 = min_hw + (max_hw - min_hw) * w1;
        let o0 = point(p0.x + px(n0.0 * hw0), p0.y + px(n0.1 * hw0));
        let i0 = point(p0.x - px(n0.0 * hw0), p0.y - px(n0.1 * hw0));
        let o1 = point(p1.x + px(n1.0 * hw1), p1.y + px(n1.1 * hw1));
        let i1 = point(p1.x - px(n1.0 * hw1), p1.y - px(n1.1 * hw1));

        let mut path = PathBuilder::fill();
        path.add_polygon(&[o0, o1, i1, i0], true);
        if let Ok(path) = path.build() {
            window.paint_path(path, color.opacity(alpha));
        }
    }
}

/// Diagonal satin frosted-glass fill for the composer and docked panels.
///
/// Paired with the clipped transcript viewport and blurred ambient floor
/// underneath, this gives the surface authentic top-left -> bottom-right
/// optical frost diffusion instead of a flat semi-transparent fill.
pub(super) fn frosted_glass_fill(
    surfaces: &Surfaces,
    accent: Hsla,
    dark: bool,
    opaque_overlay: bool,
) -> Background {
    let base = surfaces.content.blend(surfaces.composer);
    let (a_top, a_bot) = match (dark, opaque_overlay) {
        (true, false) => (0.86_f32, 0.78_f32),
        (true, true) => (0.96_f32, 0.94_f32),
        (false, false) => (0.91_f32, 0.83_f32),
        (false, true) => (0.98_f32, 0.96_f32),
    };
    let top = Hsla {
        a: a_top,
        ..base.blend(if dark {
            gpui::white().opacity(0.065)
        } else {
            gpui::white().opacity(0.55)
        })
    };
    let bottom = Hsla {
        a: a_bot,
        ..base.blend(accent.opacity(if dark { 0.035 } else { 0.025 }))
    };
    linear_gradient(
        148.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
}

fn pane_glass_stops(base: Hsla, accent: Hsla, dark: bool) -> (Hsla, Hsla) {
    // Keep dark panes true to the deep midnight-indigo base (`#131629` / `#12162d`)
    // without washing them out to gray, while preserving a whisper-subtle 148°
    // diagonal glass sheen and keeping `base.a` verbatim on both stops.
    let translucent = base.a < 0.8;
    let white_lift = match (dark, translucent) {
        (true, _) => 0.012,
        (false, true) => 0.12,
        (false, false) => 0.25,
    };
    let top = Hsla {
        a: base.a,
        ..base.blend(gpui::white().opacity(white_lift))
    };
    let bottom = Hsla {
        a: base.a,
        ..base.blend(accent.opacity(0.02))
    };
    (top, bottom)
}

/// Diagonal satin frosted-glass fill for top-level region panels.
///
/// Shares the composer's 148° top-left -> bottom-right optical sheen while
/// preserving `base.a` verbatim on both stops, so opaque/high-opacity panels
/// (like the center content pane) retain their exact solidity.
pub(super) fn pane_glass_fill(base: Hsla, accent: Hsla, dark: bool) -> Background {
    let (top, bottom) = pane_glass_stops(base, accent, dark);
    linear_gradient(
        148.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 1.),
    )
}

/// Accent-tinted glass border for top-level region panels, matching the
/// resting composer glass border (`composer_glass_border` at `focus = 0`).
pub(super) fn pane_glass_border(surfaces: &Surfaces, dark: bool) -> Hsla {
    let base: Hsla = if dark {
        rgba(0xdce4ff24).into()
    } else {
        rgba(0x2836561a).into()
    };
    base.blend(surfaces.accent_edge.opacity(if dark { 0.35 } else { 0.30 }))
}

/// Shadow bleed gutter (in px) reserved around clipped sliding sidebar
/// wrappers so outer shadows of `pane_glass_shadows` never clip during or
/// after slide animations.
pub(super) const PANE_SHADOW_BLEED: f32 = 24.;

/// Elevation + beveled-glass thickness shadows for top-level region panels:
/// uses a single bounded outer elevation shadow (avoiding stacked full-area
/// shadow quads behind translucent sidebars that would cloud their frosted
/// transparency) paired with the composer's top specular inner bevel (+ dark-
/// mode bottom inner shade). Every outer shadow layer stays strictly within
/// `PANE_SHADOW_BLEED`.
pub(super) fn pane_glass_shadows(cx: &App) -> Vec<BoxShadow> {
    let dark = cx.theme().is_dark();
    let base = vec![BoxShadow {
        color: rgba(if dark { 0x080f232c } else { 0x15244912 }).into(),
        offset: point(px(0.), px(3.5)),
        blur_radius: px(6.5),
        spread_radius: px(-1.),
        inset: false,
    }];
    composer_glass_shadows(base, 0., dark)
}

/// A texture belongs to its mounted effect. Release its atlas tile when the
/// theme changes or the element leaves the window.
struct EffectTexture<K> {
    key: K,
    image: Arc<RenderImage>,
}

fn effect_texture<K: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    key: K,
    build: fn(K) -> Arc<RenderImage>,
    window: &mut Window,
    cx: &mut App,
) -> Arc<RenderImage> {
    let cache = window.use_keyed_state(id, cx, |window, cx: &mut Context<EffectTexture<K>>| {
        cx.on_release_in(window, |state, window, _| {
            let _ = window.drop_image(state.image.clone());
        })
        .detach();
        EffectTexture {
            key,
            image: build(key),
        }
    });
    if cache.read(cx).key != key {
        cache.update(cx, |state, _| {
            let _ = window.drop_image(state.image.clone());
            state.key = key;
            state.image = build(key);
        });
    }
    cache.read(cx).image.clone()
}

/// Subtle sandblasted frosted-glass micro-texture painted inside a rounded
/// container (`radius`), giving the composer tactile matte-glass diffusion.
pub(super) fn frost_grain(
    key: impl Into<ElementId>,
    radius: Pixels,
    dark: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let image = effect_texture(key, dark, build_frost_grain_image, window, cx);
    div().absolute().inset_0().child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                if w < 16. || h < 16. {
                    return;
                }
                // Inset sampled sub-tile by ~2 texels on every side to prevent
                // sprite-atlas edge bleeding.
                let pad_x = px((w / 768.) * 2.);
                let pad_y = px((h / 128.) * 2.);
                let image_bounds = Bounds::new(
                    point(bounds.origin.x - pad_x, bounds.origin.y - pad_y),
                    size(
                        bounds.size.width + pad_x * 2.,
                        bounds.size.height + pad_y * 2.,
                    ),
                );
                let _ =
                    window.paint_image(bounds, image_bounds, Corners::all(radius), image, 0, false);
            },
        )
        .size_full(),
    )
}

const PANE_GRAIN_TEX_PX: u32 = 320;
const PANE_GRAIN_MARGIN_PX: f32 = 2.0;
const PANE_GRAIN_MAX_TILE_PX: f32 = 250.0;
const PANE_GRAIN_JITTER_PX: u32 = 64;

fn compute_pane_grain_tiles(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    scale_factor: f32,
) -> Vec<(Bounds<Pixels>, Bounds<Pixels>, Corners<Pixels>)> {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 16. || h < 16. {
        return Vec::new();
    }
    let scale = scale_factor.max(1.0);
    let x_start = f32::from(bounds.origin.x);
    let y_start = f32::from(bounds.origin.y);
    let cols = ((w * scale) / PANE_GRAIN_MAX_TILE_PX).ceil().max(1.0) as usize;
    let rows = ((h * scale) / PANE_GRAIN_MAX_TILE_PX).ceil().max(1.0) as usize;

    let mut x_edges = Vec::with_capacity(cols + 1);
    x_edges.push(x_start);
    for c in 1..cols {
        let raw = x_start + w * (c as f32 / cols as f32);
        x_edges.push((raw * scale).round() / scale);
    }
    x_edges.push(x_start + w);

    let mut y_edges = Vec::with_capacity(rows + 1);
    y_edges.push(y_start);
    for r in 1..rows {
        let raw = y_start + h * (r as f32 / rows as f32);
        y_edges.push((raw * scale).round() / scale);
    }
    y_edges.push(y_start + h);

    let tex_logical = PANE_GRAIN_TEX_PX as f32 / scale;
    let mut tiles = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        let y0 = y_edges[r];
        let y1 = y_edges[r + 1];
        if y1 - y0 <= 0. {
            continue;
        }
        for c in 0..cols {
            let x0 = x_edges[c];
            let x1 = x_edges[c + 1];
            if x1 - x0 <= 0. {
                continue;
            }
            let mut hash = (c as u32)
                .wrapping_mul(374_761_393)
                .wrapping_add((r as u32).wrapping_mul(668_265_263))
                .wrapping_add(0x9e37_79b9);
            hash = (hash ^ (hash >> 13)).wrapping_mul(1_274_126_177);
            let ox = ((hash >> 8) % (PANE_GRAIN_JITTER_PX + 1)) as f32;
            let oy = ((hash >> 16) % (PANE_GRAIN_JITTER_PX + 1)) as f32;

            let tile_bounds = Bounds::new(point(px(x0), px(y0)), size(px(x1 - x0), px(y1 - y0)));
            let pad_x = (PANE_GRAIN_MARGIN_PX + ox) / scale;
            let pad_y = (PANE_GRAIN_MARGIN_PX + oy) / scale;
            let image_bounds = Bounds::new(
                point(px(x0 - pad_x), px(y0 - pad_y)),
                size(px(tex_logical), px(tex_logical)),
            );
            let corners = Corners {
                top_left: if c == 0 && r == 0 { radius } else { px(0.) },
                top_right: if c + 1 == cols && r == 0 {
                    radius
                } else {
                    px(0.)
                },
                bottom_right: if c + 1 == cols && r + 1 == rows {
                    radius
                } else {
                    px(0.)
                },
                bottom_left: if c == 0 && r + 1 == rows {
                    radius
                } else {
                    px(0.)
                },
            };
            tiles.push((tile_bounds, image_bounds, corners));
        }
    }
    tiles
}

/// Native 1:1 physical-pixel tiled sandblasted frosted-glass micro-texture for
/// large region panels. Tiles a `320x320` noise sprite at exact device-pixel
/// density (zero magnification on any panel size or HiDPI scale) with
/// pixel-snapped interior seams and exact rounded outer corners.
pub(super) fn pane_frost_grain(
    key: impl Into<ElementId>,
    radius: Pixels,
    dark: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let image = effect_texture(key, dark, build_pane_frost_grain_image, window, cx);
    div().absolute().inset_0().child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let scale = window.scale_factor();
                for (tile_bounds, image_bounds, corners) in
                    compute_pane_grain_tiles(bounds, radius, scale)
                {
                    let _ = window.paint_image(
                        tile_bounds,
                        image_bounds,
                        corners,
                        image.clone(),
                        0,
                        false,
                    );
                }
            },
        )
        .size_full(),
    )
}

/// Applies the shared composer-matched satin frosted-glass surface to a
/// top-level region panel (`rounded(PANE_RADIUS)`, accent-tinted border,
/// opacity-preserving 148° diagonal fill, elevation + bevel shadows, and 1:1
/// native-pixel tiled micro-frost grain underlay). Pair with
/// `.child(pane_glass_rim(cx))` as the final child so top/bottom specular
/// catchlights gleam cleanly above header strips.
pub(super) fn glass_pane(
    el: Div,
    grain_key: impl Into<ElementId>,
    base: Hsla,
    surfaces: &Surfaces,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let dark = cx.theme().is_dark();
    let accent = cx.theme().ring;
    el.relative()
        .rounded(PANE_RADIUS)
        .border_1()
        .border_color(pane_glass_border(surfaces, dark))
        .shadow(pane_glass_shadows(cx))
        .overflow_hidden()
        .bg(pane_glass_fill(base, accent, dark))
        .child(pane_frost_grain(
            grain_key,
            PANE_RADIUS - px(1.),
            dark,
            window,
            cx,
        ))
}

/// Razor-fine top and bottom specular glass catchlights for a region panel.
pub(super) fn pane_glass_rim(cx: &App) -> Div {
    let dark = cx.theme().is_dark();
    let accent = cx.theme().ring;
    glass_rim(accent, PANE_RADIUS - px(1.), 0., dark)
}

fn build_frost_grain_image(dark: bool) -> Arc<RenderImage> {
    build_frost_grain_buffer(768, 128, dark)
}

fn build_pane_frost_grain_image(dark: bool) -> Arc<RenderImage> {
    build_frost_grain_buffer(PANE_GRAIN_TEX_PX, PANE_GRAIN_TEX_PX, dark)
}

fn build_frost_grain_buffer(w: u32, h: u32, dark: bool) -> Arc<RenderImage> {
    let mut bgra = vec![0_u8; (w * h * 4) as usize];
    for y in 1..(h - 1) {
        for x in 1..(w - 1) {
            // Deterministic 1:1 native-pixel micro-frost hash.
            let mut hash = x
                .wrapping_mul(374_761_393)
                .wrapping_add(y.wrapping_mul(668_265_263))
                .wrapping_add(0x9e37_79b9);
            hash = (hash ^ (hash >> 13)).wrapping_mul(1_274_126_177);
            hash ^= hash >> 16;
            let n = (hash & 0xff) as f32 / 255.;
            // Whisper-fine sandblasted frost (~1.5-2.5% alpha): tactile satin glass, never sandy.
            let (r, g, b, a) = if dark {
                let lift = (n * n) * 5.0;
                (232_u8, 238_u8, 255_u8, lift.round() as u8)
            } else if n > 0.5 {
                let a = ((n - 0.5) * 2.0 * 10.0).round() as u8;
                (255_u8, 255_u8, 255_u8, a)
            } else {
                let a = ((0.5 - n) * 2.0 * 4.0).round() as u8;
                (180_u8, 194_u8, 220_u8, a)
            };
            let i = ((y * w + x) * 4) as usize;
            bgra[i] = b;
            bgra[i + 1] = g;
            bgra[i + 2] = r;
            bgra[i + 3] = a;
        }
    }
    let buffer = RgbaImage::from_raw(w, h, bgra).expect("valid frost grain buffer");
    Arc::new(RenderImage::new([Frame::new(buffer)]))
}

/// Crisp, bounded elevation shadow for frosted-glass cards and composers inside
/// `chat_column_for` (`px_5()` = 20px horizontal gutter, `pt_4()` = 16px top
/// gutter on row 0).
///
/// In GPUI's shadow shader `blur_radius` is Gaussian sigma and the quad expands
/// by `3 * blur_radius + spread_radius`. Keeping every layer's horizontal reach
/// strictly under `20px` prevents `list(...)`'s `820px` content mask (and narrow
/// panes / side chat) from slicing off the outer shadow edge.
pub(super) fn glass_card_shadow(dark: bool) -> Vec<BoxShadow> {
    vec![
        // Tight contact shadow anchoring the glass slab cleanly.
        BoxShadow {
            color: rgba(if dark { 0x0509182e } else { 0x1524490c }).into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.5),
            spread_radius: px(0.),
            inset: false,
        },
        // Soft elevation shadow: reach = 3 * 6.5 - 1.0 = 18.5px < 20px.
        BoxShadow {
            color: rgba(if dark { 0x080f233c } else { 0x15244915 }).into(),
            offset: point(px(0.), px(3.5)),
            blur_radius: px(6.5),
            spread_radius: px(-1.),
            inset: false,
        },
    ]
}

/// Frosted-glass elevation & bevel shadows for the composer: preserves the base
/// neutral elevation shadow and adds a crisp inner top bevel (plus subtle bottom
/// shade in dark mode) for physical glass thickness, without any fuzzy colored
/// outer focus glow.
pub(super) fn composer_glass_shadows(
    base: Vec<BoxShadow>,
    focus: f32,
    dark: bool,
) -> Vec<BoxShadow> {
    let focus = focus.clamp(0., 1.);
    let mut shadows = base;

    // Top inner specular bevel (gives the slab physical beveled-glass thickness).
    shadows.push(BoxShadow {
        color: gpui::white().opacity(if dark {
            0.09 + 0.07 * focus
        } else {
            0.74 + 0.16 * focus
        }),
        offset: point(px(0.), px(1.)),
        blur_radius: px(1.2),
        spread_radius: px(0.),
        inset: true,
    });

    if dark {
        // Subtle bottom inner shade for smoked-glass depth.
        shadows.push(BoxShadow {
            color: rgba(0x05071244).into(),
            offset: point(px(0.), px(-1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: true,
        });
    }

    shadows
}

/// Razor-fine specular glass catchlight gliding along the top (and faintly the
/// bottom) straight edges of a rounded glass container, fading softly to zero
/// before the rounded corners so corners never look harsh or stair-stepped.
pub(super) fn glass_rim(color: Hsla, radius: Pixels, focus: f32, dark: bool) -> Div {
    let focus = focus.clamp(0., 1.);
    let top_peak = if dark {
        gpui::white()
            .blend(color.opacity(0.32 * focus))
            .opacity(0.20 + 0.28 * focus)
    } else {
        gpui::white()
            .blend(color.opacity(0.18 * focus))
            .opacity(0.62 + 0.26 * focus)
    };
    let bottom_peak = color.opacity(if dark {
        0.07 + 0.16 * focus
    } else {
        0.05 + 0.12 * focus
    });
    let clear_top = top_peak.opacity(0.);
    let clear_bottom = bottom_peak.opacity(0.);
    let inset_x = radius + px(6.);

    div()
        .absolute()
        .inset_0()
        .child(
            div()
                .absolute()
                .top_0()
                .left(inset_x)
                .right(inset_x)
                .h(px(1.))
                .flex()
                .child(div().h_full().flex_1().bg(linear_gradient(
                    90.,
                    linear_color_stop(clear_top, 0.),
                    linear_color_stop(top_peak, 1.),
                )))
                .child(div().h_full().flex_1().bg(linear_gradient(
                    90.,
                    linear_color_stop(top_peak, 0.),
                    linear_color_stop(clear_top, 1.),
                ))),
        )
        .child(
            div()
                .absolute()
                .bottom_0()
                .left(inset_x)
                .right(inset_x)
                .h(px(1.))
                .flex()
                .child(div().h_full().flex_1().bg(linear_gradient(
                    90.,
                    linear_color_stop(clear_bottom, 0.),
                    linear_color_stop(bottom_peak, 1.),
                )))
                .child(div().h_full().flex_1().bg(linear_gradient(
                    90.,
                    linear_color_stop(bottom_peak, 0.),
                    linear_color_stop(clear_bottom, 1.),
                ))),
        )
}

/// A compact breathing halo for small floating buttons near clipped viewport
/// edges (max reach ~9px so a >=10px margin never clips it).
pub(super) fn compact_aura<E>(
    el: E,
    id: impl Into<ElementId>,
    color: Hsla,
    dark: bool,
) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(
        id,
        looping_animation(2800).with_easing(pulsating_between(0.4, 1.0)),
        move |el, pulse| {
            let alpha = if dark { 0.34 } else { 0.24 } * pulse;
            el.shadow(vec![BoxShadow {
                color: color.opacity(alpha),
                offset: point(px(0.), px(0.)),
                blur_radius: px(5. + 3. * pulse),
                spread_radius: px(1. * pulse),
                inset: false,
            }])
        },
    )
}

/// A soft translucent sheen shaped to the exact pill capsule of a progress bar
/// (`rounded_full`), avoiding GPUI's rectangular `overflow_hidden` clip corners.
///
/// Use `oneshot = false` while work is in progress, and `oneshot = true` for a
/// single gleam when a checklist reaches 100%.
pub(super) fn progress_sheen(
    id: impl Into<ElementId>,
    color: Hsla,
    oneshot: bool,
) -> AnimationElement<Div> {
    let anim = if oneshot {
        Animation::new(Duration::from_millis(700))
    } else {
        looping_animation(1700)
    };
    div()
        .absolute()
        .inset_0()
        .with_animation(id, anim, move |el, t| {
            let eased = if oneshot {
                ease_out_cubic(t)
            } else {
                ease_in_out(t)
            };
            el.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        if cx.reduce_motion() || (oneshot && t >= 1.) {
                            return;
                        }
                        paint_pill_sheen(bounds, eased, color, window, cx);
                    },
                )
                .size_full(),
            )
        })
}

/// Pad both sides by two band widths. The entire pill then stays inside the
/// image throughout the sweep, so GPUI clips the sprite to the pill's own caps.
const SHEEN_BAND: u32 = 128;

fn build_sheen_image(color: Hsla) -> Arc<RenderImage> {
    let [r, g, b, a] = u32::from(color.to_rgb()).to_be_bytes();
    let image = RgbaImage::from_fn(5 * SHEEN_BAND, 8, |x, _| {
        let u = ((x as f32 + 0.5) / SHEEN_BAND as f32 - 2.).clamp(0., 1.);
        let alpha = (std::f32::consts::PI * u).sin().powi(2) * 0.55;
        image::Rgba([b, g, r, (a as f32 * alpha).round() as u8])
    });
    Arc::new(RenderImage::new([Frame::new(image)]))
}

fn paint_pill_sheen(
    bounds: Bounds<Pixels>,
    progress: f32,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let width = bounds.size.width;
    let height = bounds.size.height;
    if width < px(1.5) || height < px(1.) {
        return;
    }
    let image = effect_texture("sheen", color, build_sheen_image, window, cx);
    let band = (width * 0.62).max(px(12.));
    let start = bounds.left() - band + (width + band) * progress;
    let image_bounds = Bounds::new(
        point(start - band * 2., bounds.top() - height * 0.5),
        size(band * 5., height * 2.),
    );
    let corners = Corners::all(width.min(height) * 0.5);
    let _ = window.paint_image(bounds, image_bounds, corners, image, 0, false);
}

/// A crisp live status dot with an expanding, fading radar-ripple ring.
pub(super) fn pulse_beacon(id: impl Into<ElementId>, color: Hsla, size_px: f32) -> Div {
    let outer = size_px * 2.4;
    let pad = (outer - size_px) * 0.5;
    div()
        .relative()
        .size(px(size_px))
        .flex_shrink_0()
        .child(
            div()
                .absolute()
                .top(px(-pad))
                .left(px(-pad))
                .size(px(outer))
                .flex()
                .items_center()
                .justify_center()
                .child(div().rounded_full().with_animation(
                    id,
                    looping_animation(2000),
                    move |ring, t| {
                        // Hold briefly at rest before emitting the next ripple.
                        let p = (t / 0.72).clamp(0., 1.);
                        let eased = ease_out_cubic(p);
                        let diameter = size_px + (outer - size_px) * eased;
                        let alpha = if p >= 1. || t <= 0.001 {
                            0.
                        } else {
                            (1. - eased) * 0.6
                        };
                        ring.size(px(diameter))
                            .border_1()
                            .border_color(color.opacity(alpha))
                    },
                )),
        )
        .child(div().size_full().rounded_full().bg(color))
}

/// Adds a gentle breathing border tint + subtle inset glow to glass cards that
/// need the user's decision (approvals, questions), preserving their base
/// frosted-glass elevation and top bevel shadows.
pub(super) fn attention_card<E>(
    el: E,
    id: impl Into<ElementId>,
    base_border: Hsla,
    accent: Hsla,
    base_shadows: Vec<BoxShadow>,
    dark: bool,
) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(
        id,
        looping_animation(2600).with_easing(pulsating_between(0.18, 0.46)),
        move |el, pulse| {
            let mut shadows = composer_glass_shadows(base_shadows.clone(), pulse, dark);
            shadows.push(BoxShadow {
                color: accent.opacity(0.08 * pulse),
                offset: point(px(0.), px(0.)),
                blur_radius: px(10.),
                spread_radius: px(0.),
                inset: true,
            });
            el.border_color(base_border.blend(accent.opacity(pulse)))
                .shadow(shadows)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn glass_card_shadow_fits_within_chat_column_gutter() {
        for dark in [false, true] {
            let shadows = glass_card_shadow(dark);
            assert!(!shadows.is_empty());
            for shadow in shadows {
                if shadow.inset {
                    continue;
                }
                let margin = 3.0 * f32::from(shadow.blur_radius) + f32::from(shadow.spread_radius);
                let horiz_reach = margin + f32::from(shadow.offset.x).abs();
                let top_reach = margin - f32::from(shadow.offset.y);
                assert!(
                    horiz_reach <= 20.0,
                    "dark={dark} horizontal reach {horiz_reach} exceeds 20px column padding"
                );
                assert!(
                    top_reach <= 16.0,
                    "dark={dark} top reach {top_reach} exceeds 16px first-row top padding"
                );
            }
        }
    }

    #[::core::prelude::v1::test]
    fn rounded_perimeter_is_continuous_at_all_junctions() {
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(400.), px(120.)));
        let p = RoundedPerimeter::from_bounds(bounds, px(18.)).expect("valid perimeter");
        let junctions = [
            0.0,
            p.sw,
            p.sw + p.arc,
            p.sw + p.arc + p.sh,
            p.sw + 2. * p.arc + p.sh,
            2. * p.sw + 2. * p.arc + p.sh,
            2. * p.sw + 3. * p.arc + p.sh,
            2. * p.sw + 3. * p.arc + 2. * p.sh,
            p.total,
        ];
        for j in junctions {
            let (p_before, n_before) = p.sample(j - 1e-3);
            let (p_after, n_after) = p.sample(j + 1e-3);
            let dx = (f32::from(p_before.x) - f32::from(p_after.x)).abs();
            let dy = (f32::from(p_before.y) - f32::from(p_after.y)).abs();
            assert!(dx < 0.01 && dy < 0.01, "position discontinuity at s={j}");
            assert!(
                (n_before.0 - n_after.0).abs() < 0.01 && (n_before.1 - n_after.1).abs() < 0.01,
                "normal discontinuity at s={j}"
            );
            let len = (n_after.0 * n_after.0 + n_after.1 * n_after.1).sqrt();
            assert!((len - 1.0).abs() < 1e-4, "non-unit normal at s={j}");
        }
    }

    #[::core::prelude::v1::test]
    fn comet_profile_fades_smoothly_at_both_ends() {
        assert_eq!(comet_profile(0.0), 0.0);
        assert_eq!(comet_profile(1.0), 0.0);
        assert!(comet_profile(0.02) < 0.015);
        assert!(comet_profile(0.98) < 0.015);
        let (peak_i, peak) = (1..100)
            .map(|i| (i, comet_profile(i as f32 / 100.)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        assert!(peak > 0.99);
        assert!(
            (55..=70).contains(&peak_i),
            "peak should sit closer to the leading head, got {peak_i}%"
        );
    }

    #[::core::prelude::v1::test]
    fn beam_subdivision_is_dense_on_corners() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(110.)));
        let p = RoundedPerimeter::from_bounds(bounds, px(18.)).expect("valid perimeter");
        // Span cleanly across the bottom-left corner arc.
        let corner_start = 2. * p.sw + 2. * p.arc + p.sh;
        let samples = p.sample_beam(corner_start - 40., 120.);
        // Every adjacent pair along the corner arc must have chord length <= 1.8px
        // (sagitta error < 0.025px for r = 17.5px).
        let mut corner_segments = 0usize;
        for pair in samples.windows(2) {
            let (p0, _, _) = pair[0];
            let (p1, _, _) = pair[1];
            let x0 = f32::from(p0.x);
            let y0 = f32::from(p0.y);
            let x1 = f32::from(p1.x);
            let y1 = f32::from(p1.y);
            let in_bl_corner = x0 < p.x_min + p.r - 0.5 && y0 > p.y_max - p.r + 0.5;
            if in_bl_corner {
                corner_segments += 1;
                let chord = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
                assert!(chord <= 1.9, "corner chord too coarse: {chord}px");
            }
        }
        assert!(
            corner_segments >= 16,
            "expected dense corner arc segments, got {corner_segments}"
        );
    }

    #[::core::prelude::v1::test]
    fn sheen_has_clear_margins_and_a_symmetric_peak() {
        let image = build_sheen_image(gpui::white());
        let pixels = image.as_bytes(0).unwrap().as_chunks::<4>().0;
        let band = SHEEN_BAND as usize;
        for row in pixels.chunks_exact(5 * band) {
            assert!(row[..2 * band].iter().all(|pixel| pixel[3] == 0));
            assert!(row[3 * band..].iter().all(|pixel| pixel[3] == 0));
            assert_eq!(row[2 * band + band / 2][3], 140);
            assert!(row.iter().eq(row.iter().rev()));
        }
    }

    #[::core::prelude::v1::test]
    fn pane_grain_tiles_stay_native_1to1_unscaled_with_safe_margins_and_exact_corners() {
        let radius = PANE_RADIUS - px(1.);
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            for (w, h) in [(240., 900.), (960., 840.), (1440., 900.), (180., 200.)] {
                let bounds = Bounds::new(point(px(12.5), px(40.)), size(px(w), px(h)));
                let tiles = compute_pane_grain_tiles(bounds, radius, scale);
                assert!(!tiles.is_empty());

                let mut total_area = 0.0_f32;
                let mut rounded_corners = 0usize;
                for (tile, img, corners) in &tiles {
                    let tw = f32::from(tile.size.width);
                    let th = f32::from(tile.size.height);
                    total_area += tw * th;

                    // Exact 1:1 physical device pixel mapping: zero magnification!
                    let iw_dev = f32::from(img.size.width) * scale;
                    let ih_dev = f32::from(img.size.height) * scale;
                    assert!((iw_dev - PANE_GRAIN_TEX_PX as f32).abs() < 1e-2);
                    assert!((ih_dev - PANE_GRAIN_TEX_PX as f32).abs() < 1e-2);

                    // Strictly >= 1.5 texels inset on all 4 sides to prevent atlas bleeding.
                    let left_m = f32::from(tile.origin.x - img.origin.x) * scale;
                    let top_m = f32::from(tile.origin.y - img.origin.y) * scale;
                    let right_m = f32::from(
                        (img.origin.x + img.size.width) - (tile.origin.x + tile.size.width),
                    ) * scale;
                    let bottom_m = f32::from(
                        (img.origin.y + img.size.height) - (tile.origin.y + tile.size.height),
                    ) * scale;
                    assert!(
                        left_m >= 1.5 && top_m >= 1.5 && right_m >= 1.5 && bottom_m >= 1.5,
                        "scale={scale} ({w}x{h}) atlas margins too tight: ({left_m}, {top_m}, {right_m}, {bottom_m})"
                    );

                    // Corner tiles must be much larger than corner radius so arcs never clamp.
                    for r in [
                        corners.top_left,
                        corners.top_right,
                        corners.bottom_right,
                        corners.bottom_left,
                    ] {
                        if r > px(0.) {
                            rounded_corners += 1;
                            assert_eq!(r, radius);
                            assert!(tw >= f32::from(radius) * 2. && th >= f32::from(radius) * 2.);
                        }
                    }
                }
                assert_eq!(
                    rounded_corners, 4,
                    "exactly 4 outer corners must be rounded"
                );
                assert!(
                    (total_area - w * h).abs() < 1e-1,
                    "tiles must cover bounds seamlessly"
                );
            }
        }
    }
}

#[cfg(test)]
mod pane_glass_tests {
    use super::{PANE_SHADOW_BLEED, pane_glass_shadows, pane_glass_stops};
    use crate::ui::appearance::{Appearance, Surfaces, ThemeChoice};
    use gpui::{Context, IntoElement, Render, TestAppContext, Window, component::ActiveTheme, div};

    #[gpui::test]
    fn pane_glass_fill_preserves_center_and_sidebar_opacity(cx: &mut TestAppContext) {
        struct Empty;
        impl Render for Empty {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        cx.update(gpui::init);
        let (_, cx) = cx.add_window_view(|_, _| Empty);

        for theme in [ThemeChoice::Dark, ThemeChoice::Light] {
            for frosted in [true, false] {
                cx.update(|window, cx| {
                    Appearance {
                        theme,
                        frosted_glass: frosted,
                        ..Appearance::default()
                    }
                    .apply(window, cx);
                    let dark = cx.theme().is_dark();
                    let accent = cx.theme().ring;
                    let surfaces = Surfaces::for_mode(frosted, cx);

                    for base in [surfaces.content, surfaces.sidebar] {
                        let (top, bottom) = pane_glass_stops(base, accent, dark);
                        assert!(
                            (top.a - base.a).abs() < 1e-5,
                            "top stop alpha must match base.a"
                        );
                        assert!(
                            (bottom.a - base.a).abs() < 1e-5,
                            "bottom stop alpha must match base.a"
                        );
                    }

                    let shadows = pane_glass_shadows(cx);
                    let outer_shadows: Vec<_> = shadows.iter().filter(|s| !s.inset).collect();
                    assert_eq!(
                        outer_shadows.len(),
                        1,
                        "region panes should use a single outer shadow so translucent sidebars stay clear"
                    );
                    let baseline_alpha = Surfaces::pane_shadow(cx)[0].color.a;
                    assert!(
                        outer_shadows[0].color.a <= baseline_alpha + 1e-5,
                        "outer shadow alpha should not exceed original pane_shadow"
                    );
                    assert!(shadows.iter().any(|s| s.inset));
                    for shadow in outer_shadows {
                        let margin =
                            3.0 * f32::from(shadow.blur_radius) + f32::from(shadow.spread_radius);
                        let horiz_reach = margin + f32::from(shadow.offset.x).abs();
                        let top_reach = margin - f32::from(shadow.offset.y);
                        let bottom_reach = margin + f32::from(shadow.offset.y);
                        assert!(
                            horiz_reach <= PANE_SHADOW_BLEED
                                && top_reach <= PANE_SHADOW_BLEED
                                && bottom_reach <= PANE_SHADOW_BLEED,
                            "outer shadow reach ({horiz_reach}, {top_reach}, {bottom_reach}) exceeds PANE_SHADOW_BLEED ({PANE_SHADOW_BLEED})"
                        );
                    }
                });
            }
        }
    }

    #[gpui::test]
    fn shadow_bleed_sidebar_wrapper_preserves_geometry_and_does_not_block_clicks(
        cx: &mut TestAppContext,
    ) {
        use gpui::{
            Bounds, InteractiveElement, MouseButton, ParentElement, Pixels, Styled, canvas, point,
            px,
        };
        use std::cell::RefCell;
        use std::rc::Rc;

        struct LayoutProbe {
            left_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
            center_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
            right_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
            activity_clicks: Rc<RefCell<usize>>,
            title_clicks: Rc<RefCell<usize>>,
        }

        impl Render for LayoutProbe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let bleed = px(PANE_SHADOW_BLEED);
                let left_bounds = self.left_bounds.clone();
                let center_bounds = self.center_bounds.clone();
                let right_bounds = self.right_bounds.clone();
                let activity_clicks = self.activity_clicks.clone();
                let title_clicks = self.title_clicks.clone();
                div()
                    .flex()
                    .flex_col()
                    .w(px(800.))
                    .h(px(600.))
                    .child(
                        div()
                            .id("probe-titlebar")
                            .h(px(40.))
                            .w_full()
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                *title_clicks.borrow_mut() += 1;
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_stretch()
                            .flex_1()
                            .min_h_0()
                            .px(px(10.))
                            .pb(px(10.))
                            .child(
                                div()
                                    .id("probe-activity")
                                    .w(px(50.))
                                    .h_full()
                                    .flex_shrink_0()
                                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                        *activity_clicks.borrow_mut() += 1;
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_start()
                                    .w(px(210. + PANE_SHADOW_BLEED))
                                    .ml(-bleed)
                                    .pl(bleed)
                                    .my(-bleed)
                                    .py(bleed)
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_shrink_0()
                                            .w(px(210.))
                                            .h_full()
                                            .items_stretch()
                                            .child(
                                                div().w(px(200.)).min_h_0().flex_shrink_0().child(
                                                    canvas(
                                                        move |bounds, _, _| {
                                                            *left_bounds.borrow_mut() =
                                                                Some(bounds);
                                                        },
                                                        |_, _, _, _| {},
                                                    )
                                                    .size_full(),
                                                ),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_stretch()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .child(
                                        div().flex_1().min_w_0().min_h_0().child(
                                            canvas(
                                                move |bounds, _, _| {
                                                    *center_bounds.borrow_mut() = Some(bounds);
                                                },
                                                |_, _, _, _| {},
                                            )
                                            .size_full(),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .justify_end()
                                            .w(px(160. + PANE_SHADOW_BLEED))
                                            .mr(-bleed)
                                            .pr(bleed)
                                            .my(-bleed)
                                            .py(bleed)
                                            .flex_shrink_0()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .flex_shrink_0()
                                                    .w(px(160.))
                                                    .h_full()
                                                    .items_stretch()
                                                    .child(div().w(px(10.)).h_full())
                                                    .child(
                                                        div().w(px(150.)).h_full().child(
                                                            canvas(
                                                                move |bounds, _, _| {
                                                                    *right_bounds.borrow_mut() =
                                                                        Some(bounds);
                                                                },
                                                                |_, _, _, _| {},
                                                            )
                                                            .size_full(),
                                                        ),
                                                    ),
                                            ),
                                    ),
                            )
                            .child(div().w(px(50.)).h_full().flex_shrink_0()),
                    )
            }
        }

        cx.update(gpui::init);
        let left_bounds = Rc::new(RefCell::new(None));
        let center_bounds = Rc::new(RefCell::new(None));
        let right_bounds = Rc::new(RefCell::new(None));
        let activity_clicks = Rc::new(RefCell::new(0));
        let title_clicks = Rc::new(RefCell::new(0));
        let (_, cx) = cx.add_window_view(|_, _| LayoutProbe {
            left_bounds: left_bounds.clone(),
            center_bounds: center_bounds.clone(),
            right_bounds: right_bounds.clone(),
            activity_clicks: activity_clicks.clone(),
            title_clicks: title_clicks.clone(),
        });
        cx.run_until_parked();
        cx.update(|w, cx| w.draw(cx).clear(cx));

        let left = left_bounds.borrow().expect("left sidebar painted");
        let center = center_bounds.borrow().expect("center pane painted");
        let right = right_bounds.borrow().expect("right sidebar painted");

        // All three panes must share the exact same top y (40px) and height (550px).
        assert_eq!(left.origin.y, center.origin.y);
        assert_eq!(right.origin.y, center.origin.y);
        assert_eq!(left.size.height, center.size.height);
        assert_eq!(right.size.height, center.size.height);
        // Horizontal positions must match exact un-bled layout math.
        assert_eq!(left.origin.x, px(60.));
        assert_eq!(left.size.width, px(200.));
        assert_eq!(center.origin.x, px(270.));
        assert_eq!(right.origin.x, px(590.));
        assert_eq!(right.size.width, px(150.));

        // Clicking inside the negative-margin bleed zones over activity bar & titlebar must still hit them.
        cx.simulate_mouse_down(
            point(px(50.), px(80.)),
            MouseButton::Left,
            Default::default(),
        );
        cx.simulate_mouse_down(
            point(px(120.), px(30.)),
            MouseButton::Left,
            Default::default(),
        );
        assert_eq!(*activity_clicks.borrow(), 1);
        assert_eq!(*title_clicks.borrow(), 1);
    }
}
