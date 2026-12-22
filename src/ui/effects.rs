//! Small decorative motion effects shared across the workbench.
//!
//! Every effect is built on GPUI's own animation primitives, so all of them
//! automatically honour `App::reduce_motion` (oneshot effects jump to their
//! end state, looping ones freeze on their first frame).

use super::*;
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
/// element first painted long after that) renders untouched. The wrapper is
/// applied unconditionally so the element id path of its descendants stays
/// stable for the lifetime of the row.
pub(super) fn enter_rise<E>(
    el: E,
    id: impl Into<ElementId>,
    appended_at: Option<Instant>,
) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(id, Animation::new(ENTER_DURATION), move |el, t| {
        let Some(appended_at) = appended_at else {
            return el;
        };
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

/// A slow, synced "breathing" opacity loop for live status text.
pub(super) fn breathe<E>(el: E, id: impl Into<ElementId>, min: f32) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    el.with_animation(
        id,
        Animation::new(Duration::from_millis(2200))
            .repeat_synced()
            .with_max_fps(24.)
            .with_easing(pulsating_between(min, 1.)),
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
    div().absolute().inset_0().with_animation(
        id,
        Animation::new(Duration::from_millis(3200))
            .repeat_synced()
            .with_max_fps(60.),
        move |el, t| {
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
        },
    )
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
    const STEPS: usize = 36;
    let Some(perimeter) = RoundedPerimeter::from_bounds(bounds, radius) else {
        return;
    };
    let beam_len = (perimeter.total * 0.30)
        .clamp(150., 360.)
        .min(perimeter.total * 0.85);
    let head = phase.rem_euclid(1.) * perimeter.total;
    let tail = head - beam_len;

    // Sample centerline positions, outward normals, and smooth profile once so
    // all layers share exact vertex coordinates with zero overlap or seams.
    let mut samples = [(Point::default(), (0.0_f32, 0.0_f32), 0.0_f32); STEPS + 1];
    for (i, slot) in samples.iter_mut().enumerate() {
        let u = i as f32 / STEPS as f32;
        let (pt, norm) = perimeter.sample(tail + beam_len * u);
        *slot = (pt, norm, comet_profile(u));
    }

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

    // 1. Soft outer ambient glow
    paint_comet_layer(
        &samples,
        color,
        if dark { 0.16 } else { 0.12 } * intensity,
        0.6,
        2.5_f32.min(max_hw),
        1.0,
        window,
    );
    // 2. Mid glow bridging the halo into the 1px border
    paint_comet_layer(
        &samples,
        color,
        if dark { 0.26 } else { 0.22 } * intensity,
        0.5,
        1.45_f32.min(max_hw),
        1.0,
        window,
    );
    // 3. Border-hugging primary beam (tapers to exact 1px border width at ends)
    paint_comet_layer(
        &samples,
        color,
        0.92 * intensity,
        0.5,
        0.85_f32.min(max_hw),
        1.0,
        window,
    );
    // 4. Luminous core highlight (stays visible even on an already-focused ring border)
    paint_comet_layer(
        &samples,
        core_color,
        if dark { 0.68 } else { 0.58 } * intensity,
        0.42,
        0.62_f32.min(max_hw),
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
    let solid_st = (point(0., 1.), point(0., 1.), point(0., 1.));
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

        let mut path = Path::new(o0);
        path.push_triangle((o0, o1, i1), solid_st);
        path.push_triangle((o0, i1, i0), solid_st);
        window.paint_path(path, color.opacity(alpha));
    }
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
        Animation::new(Duration::from_millis(2800))
            .repeat_synced()
            .with_max_fps(24.)
            .with_easing(pulsating_between(0.4, 1.0)),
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
        Animation::new(Duration::from_millis(1700))
            .repeat_synced()
            .with_max_fps(60.)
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
                        paint_pill_sheen(bounds, eased, color, window);
                    },
                )
                .size_full(),
            )
        })
}

/// Exact vertical half-height of a full-pill capsule `[x0, x1]` with cap radius
/// `r` at horizontal coordinate `x`.
fn pill_half_height(x: f32, x0: f32, x1: f32, r: f32) -> f32 {
    if x <= x0 || x >= x1 || r <= 0. {
        return 0.;
    }
    let dx = if x < x0 + r {
        (x0 + r) - x
    } else if x > x1 - r {
        x - (x1 - r)
    } else {
        0.
    };
    (r * r - dx * dx).max(0.).sqrt()
}

fn paint_pill_sheen(bounds: Bounds<Pixels>, progress: f32, color: Hsla, window: &mut Window) {
    const STEPS: usize = 24;
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 1.5 || h < 1. {
        return;
    }
    let x1 = x0 + w;
    let r = (h * 0.5).min(w * 0.5);
    let cy = y0 + h * 0.5;

    let band_w = (w * 0.62).max(12.);
    let band_start = x0 - band_w + (w + band_w) * progress;
    let band_end = band_start + band_w;
    let s0 = band_start.max(x0);
    let s1 = band_end.min(x1);
    if s1 <= s0 + 0.1 {
        return;
    }

    let mut xs = Vec::with_capacity(STEPS + 9);
    for i in 0..=STEPS {
        xs.push(s0 + (s1 - s0) * (i as f32 / STEPS as f32));
    }
    // Include extra points along the semicircular left/right caps so the
    // sheen conforms tightly to the pill ends at any width.
    for cap_x in [
        x0 + r * 0.25,
        x0 + r * 0.55,
        x0 + r,
        x1 - r,
        x1 - r * 0.55,
        x1 - r * 0.25,
    ] {
        if cap_x > s0 && cap_x < s1 {
            xs.push(cap_x);
        }
    }
    xs.sort_by(f32::total_cmp);

    let solid_st = (point(0., 1.), point(0., 1.), point(0., 1.));
    for pair in xs.windows(2) {
        let xa = pair[0];
        let xb = pair[1];
        if xb - xa <= 1e-3 {
            continue;
        }
        let x_mid = 0.5 * (xa + xb);
        let u = ((x_mid - band_start) / band_w).clamp(0., 1.);
        let alpha = (std::f32::consts::PI * u).sin().max(0.).powi(2) * 0.55;
        if alpha <= 0.003 {
            continue;
        }
        let ha = pill_half_height(xa, x0, x1, r);
        let hb = pill_half_height(xb, x0, x1, r);
        if ha <= 1e-3 && hb <= 1e-3 {
            continue;
        }
        let top_a = point(px(xa), px(cy - ha));
        let bot_a = point(px(xa), px(cy + ha));
        let top_b = point(px(xb), px(cy - hb));
        let bot_b = point(px(xb), px(cy + hb));

        let mut path = Path::new(top_a);
        path.push_triangle((top_a, top_b, bot_b), solid_st);
        path.push_triangle((top_a, bot_b, bot_a), solid_st);
        window.paint_path(path, color.opacity(alpha));
    }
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
                .child(
                    div().rounded_full().with_animation(
                        id,
                        Animation::new(Duration::from_millis(2000))
                            .repeat_synced()
                            .with_max_fps(24.),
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
                    ),
                ),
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
        Animation::new(Duration::from_millis(2600))
            .repeat_synced()
            .with_max_fps(24.)
            .with_easing(pulsating_between(0.18, 0.46)),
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
    fn pill_half_height_matches_semicircular_caps() {
        let (x0, x1, r) = (10., 70., 2.);
        assert_eq!(pill_half_height(x0, x0, x1, r), 0.);
        assert_eq!(pill_half_height(x1, x0, x1, r), 0.);
        assert!((pill_half_height(x0 + r, x0, x1, r) - r).abs() < 1e-5);
        assert!((pill_half_height(x1 - r, x0, x1, r) - r).abs() < 1e-5);
        assert!((pill_half_height(40., x0, x1, r) - r).abs() < 1e-5);
        assert!((pill_half_height(x0 + 1., x0, x1, r) - 3.0_f32.sqrt()).abs() < 1e-4);
        assert!((pill_half_height(x1 - 1., x0, x1, r) - 3.0_f32.sqrt()).abs() < 1e-4);
    }
}
