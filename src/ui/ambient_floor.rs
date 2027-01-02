//! Ambient optical horizon ground painted beneath the main chat composer.
//!
//! Inspired by Obsidian Prism's optical horizon material: a low-profile,
//! translucent frosted-mist surface with linear-space prismatic dispersion and
//! continuous volumetric swells receding smoothly from the bottom horizon.
//! All outer edges dissolve seamlessly into the pane without hard borders,
//! horizontal banding, or aliased speckles.
//!
//! While an agent turn is running, irregular FBM-driven swells and luminous
//! breathing surge organically across the ground plane; at rest it settles
//! into a quiet, shallow breathing haze.

use super::*;
use image::{Frame, RgbaImage};
use std::time::Instant;

/// Target height of the docked ground dome relative to the viewport — tall
/// enough for the elliptical glow to arch gracefully above the composer and
/// live status row without getting flattened against the top edge.
const HEIGHT_FRACTION: f32 = 0.34;
const MIN_HEIGHT_PX: f32 = 190.;
const MAX_HEIGHT_PX: f32 = 310.;

/// Centered landing aura height relative to the viewport — generous enough to
/// comfortably envelop the hero icon, title, bot pills, and composer with soft
/// outer fade on all four sides.
const CENTER_HEIGHT_FRACTION: f32 = 0.72;
const MIN_CENTER_HEIGHT_PX: f32 = 480.;
const MAX_CENTER_HEIGHT_PX: f32 = 680.;

/// The low-frequency mist is bilinearly upscaled to the current pane bounds.
const FIXED_BUF_W: u32 = 320;
const FIXED_BUF_H: u32 = 128;

/// Coarse 2D grid divisor for smooth domain-warped volumetric mist & 3D waves.
const CLOUD_STEP: usize = 4;

const TAU: f32 = std::f32::consts::TAU;

/// One texture being displayed and at most one being rasterized. A slow worker
/// can never queue stale frames or hold up input, layout or paint.
#[derive(Default)]
struct FloorCache {
    image: Option<Arc<RenderImage>>,
    pending: Option<Task<()>>,
    theme_key: Option<ThemeKey>,
    rendered: Option<RenderedParams>,
    last_tick: Option<Instant>,
    time: FloorTime,
    smoothed_energy: f32,
    smoothed_pace: f32,
    initialized: bool,
}

impl FloorCache {
    fn frame_delay(&self, now: Instant, energy: f32, pace: f32) -> Duration {
        let Some(last) = self.last_tick else {
            return Duration::ZERO;
        };
        let interval = if energy > 0.001 {
            Duration::from_millis(lerp(46.0, 34.0, pace.clamp(0., 1.)).round() as u64)
        } else {
            Duration::from_millis(100)
        };
        interval.saturating_sub(now.duration_since(last))
    }
}

/// Maps live generation throughput (`tokens/s`) onto a perceptually balanced
/// pace factor in `[0.0, 1.0]`.
///
/// Uses a logarithmic response (`knee = 18 tok/s`, saturating near `180 tok/s`)
/// so slow reasoning (`10–25 tok/s`), standard streaming (`40–80 tok/s`), and
/// high-speed bursts (`120–180+ tok/s`) remain visually distinct.
pub(super) fn tokens_per_sec_to_pace(tokens_per_sec: f32) -> f32 {
    if !tokens_per_sec.is_finite() || tokens_per_sec <= 0.0 {
        return 0.0;
    }
    const KNEE: f32 = 18.0;
    const MAX_TPS: f32 = 180.0;
    ((1.0 + tokens_per_sec / KNEE).ln() / (1.0 + MAX_TPS / KNEE).ln()).clamp(0.0, 1.0)
}

/// Resolves target `(energy, pace)` for the ambient floor from turn state and
/// live `tokens/s`.
///
/// - Idle: `(0.0, 0.0)` calm haze.
/// - Running with `0 tok/s` (thinking silently / running tools): `(0.34, 0.0)`
///   quiet alive standby glow.
/// - Active streaming: swells smoothly up to `(1.0, 1.0)` as `tokens/s` rises.
pub(super) fn floor_drive(running: bool, tokens_per_sec: f32) -> (f32, f32) {
    if !running {
        return (0.0, 0.0);
    }
    let pace = tokens_per_sec_to_pace(tokens_per_sec);
    (0.34 + 0.66 * pace, pace)
}

#[inline]
fn smooth_towards(current: f32, target: f32, dt: f32, rise_tau: f32, fall_tau: f32) -> f32 {
    let tau = if target > current { rise_tau } else { fall_tau };
    let alpha = 1.0 - (-dt / tau.max(0.001)).exp();
    let next = current + (target - current) * alpha;
    if (target - next).abs() < 0.0005 {
        target
    } else {
        next
    }
}

/// Integrate the extra speed while running. Multiplying total uptime by the
/// current energy or token pace would make transitions jump further the longer
/// the app ran.
#[derive(Clone, Copy, Default)]
struct FloorTime {
    elapsed: f64,
    energized: f64,
    pace_energized: f64,
    wave_run: f64,
    breath_run: f64,
}

impl FloorTime {
    fn advance(&mut self, delta: Duration, energy: f32, pace: f32) {
        let seconds = delta.as_secs_f64();
        let e = f64::from(energy.clamp(0., 1.));
        let p = f64::from(pace.clamp(0., 1.));
        self.elapsed += seconds;
        self.energized += seconds * e;
        self.pace_energized += seconds * e * p;
        self.wave_run += seconds * (0.68 + 1.12 * p);
        self.breath_run += seconds * (0.62 + 0.66 * p);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThemeKey {
    dark: bool,
    accent_bits: [u16; 3],
}

impl ThemeKey {
    fn new(dark: bool, accent: Hsla) -> Self {
        let q = |v: f32| (v.clamp(0., 1.) * 1000.).round() as u16;
        Self {
            dark,
            accent_bits: [q(accent.h), q(accent.s), q(accent.l)],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RenderedParams {
    energy_q: u16,
    pace_q: u16,
    sink_q: u16,
    aspect_q: u16,
}

impl RenderedParams {
    fn new(energy: f32, pace: f32, sink: f32, aspect: f32) -> Self {
        Self {
            energy_q: (energy.clamp(0., 1.) * 200.).round() as u16,
            pace_q: (pace.clamp(0., 1.) * 200.).round() as u16,
            sink_q: (sink.clamp(0., 1.) * 200.).round() as u16,
            aspect_q: (aspect.clamp(1.6, 8.0) * 4.).round() as u16,
        }
    }
}

/// Resolved vertical geometry of the mist box and how far the mist cloud has
/// sunk past the pane's bottom edge (`0.0` = floating cleanly above or just
/// touching the bottom edge with all four sides feathered; `1.0` = cloud center
/// resting on the bottom edge in the docked horizon state).
#[derive(Clone, Copy, Debug)]
struct FloorLayout {
    bottom: f32,
    height: f32,
    sink: f32,
}

fn compute_floor_layout(bottom_lift: f32, viewport_h: f32, t: f32) -> FloorLayout {
    let t = t.clamp(0., 1.);
    let docked_h = (viewport_h * HEIGHT_FRACTION).clamp(MIN_HEIGHT_PX, MAX_HEIGHT_PX);
    let center_h =
        (viewport_h * CENTER_HEIGHT_FRACTION).clamp(MIN_CENTER_HEIGHT_PX, MAX_CENTER_HEIGHT_PX);
    let center_ry = center_h * 0.5;
    // Center the landing aura around the midpoint of the composer + hero stack
    // (`bottom_lift + 145px`) so it wraps generously above the hero icon and
    // below the composer.
    let center_bottom = (bottom_lift + 145. - center_ry).max(0.);
    let center_cy = center_bottom + center_ry;

    let cy = center_cy * t;
    let ry = lerp(docked_h, center_ry, t);
    let cloud_bottom = cy - ry;
    let cloud_top = cy + ry;
    let bottom = cloud_bottom.max(0.);
    let height = (cloud_top - bottom).max(1.);
    let sink = (1. - cy / ry.max(1.)).clamp(0., 1.);
    FloorLayout {
        bottom,
        height,
        sink,
    }
}

/// Mounts the optical ambient floor inside a `relative()` chat pane.
///
/// Uses the same `dock_spring` as the composer: in the initial empty/landing
/// state (`p = 1`) it floats centered behind the hero and composer with all
/// four edges softly feathered; once the first message is sent (`p -> 0`) the
/// unbroken mist cloud glides down with the composer, sinks naturally past the
/// real bottom edge of the pane (never clipping mid-air), and only then
/// settles into the low-profile optical horizon floor along the bottom edge.
#[allow(clippy::too_many_arguments)]
pub(super) fn ambient_floor(
    id: impl Into<ElementId>,
    spring_id: impl Into<ElementId>,
    dock_spring: SpringAnimation<f32>,
    bottom_lift: f32,
    viewport_h: f32,
    accent: Hsla,
    energy: f32,
    pace: f32,
    dark: bool,
    animate: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let energy = energy.clamp(0., 1.);
    let pace = pace.clamp(0., 1.);
    let cache = local_view(id, window, cx, |window, cx: &mut Context<FloorCache>| {
        cx.observe_window_visibility(window, |state, visibility, _, cx| {
            state.pending = None;
            state.last_tick = None;
            if visibility.is_visible() {
                cx.notify();
            }
        })
        .detach();
        cx.observe_window_activation(window, |state, _, cx| {
            state.pending = None;
            state.last_tick = None;
            cx.notify();
        })
        .detach();
        cx.on_release_in(window, |state, window, _| {
            if let Some(image) = state.image.take() {
                let _ = window.drop_image(image);
            }
        })
        .detach();
        FloorCache::default()
    });

    div()
        .absolute()
        .left_0()
        .right_0()
        .with_spring(spring_id, dock_spring, move |el, p| {
            let layout = compute_floor_layout(bottom_lift, viewport_h, p);
            el.bottom(px(layout.bottom))
                .h(px(layout.height))
                .child(floor_canvas(
                    cache,
                    accent,
                    energy,
                    pace,
                    dark,
                    animate,
                    layout.sink,
                ))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn floor_canvas(
    cache: Entity<FloorCache>,
    accent: Hsla,
    energy: f32,
    pace: f32,
    dark: bool,
    animate: bool,
    sink: f32,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            paint_floor(
                bounds, &cache, accent, energy, pace, dark, animate, sink, window, cx,
            );
        },
    )
    .size_full()
}

#[allow(clippy::too_many_arguments)]
fn paint_floor(
    bounds: Bounds<Pixels>,
    cache: &Entity<FloorCache>,
    accent: Hsla,
    energy: f32,
    pace: f32,
    dark: bool,
    animate: bool,
    sink: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let w_px = f32::from(bounds.size.width);
    let h_px = f32::from(bounds.size.height);
    if w_px < 60. || h_px < 40. {
        return;
    }

    let energy = energy.clamp(0., 1.);
    let pace = pace.clamp(0., 1.);
    let sink = sink.clamp(0., 1.);
    let aspect = (w_px / h_px.max(1.)).clamp(1.6, 8.0);
    let theme_key = ThemeKey::new(dark, accent);
    let target_params = RenderedParams::new(energy, pace, sink, aspect);
    let image = cache.update(cx, |state, cx| {
        if !window.is_visible() {
            state.pending = None;
            state.last_tick = None;
            return state.image.clone();
        }
        if !state.initialized || !animate {
            state.smoothed_energy = energy;
            state.smoothed_pace = pace;
            state.initialized = true;
        }
        if !animate {
            state.last_tick = None;
        }
        if state.theme_key != Some(theme_key) {
            state.pending = None;
            state.rendered = None;
            state.theme_key = Some(theme_key);
            if let Some(old) = state.image.take() {
                let _ = window.drop_image(old);
            }
        }
        if state.pending.is_none() && (animate || state.rendered != Some(target_params)) {
            // Pace texture generation independently of input, scrolling and display refresh.
            let active_energy = state.smoothed_energy.max(energy);
            let active_pace = state.smoothed_pace.max(pace);
            let delay =
                state.frame_delay(cx.background_executor().now(), active_energy, active_pace);
            let previous = state.last_tick;
            let mut time = state.time;
            let mut cur_energy = state.smoothed_energy;
            let mut cur_pace = state.smoothed_pace;
            state.pending = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let now = cx.background_executor().now();
                if let Some(previous) = previous {
                    let delta = now.saturating_duration_since(previous);
                    let dt = delta.as_secs_f32();
                    cur_energy = smooth_towards(cur_energy, energy, dt, 0.28, 0.65);
                    cur_pace = smooth_towards(cur_pace, pace, dt, 0.24, 0.55);
                    time.advance(delta, cur_energy, cur_pace);
                }
                let rendered_params = RenderedParams::new(cur_energy, cur_pace, sink, aspect);
                let image = cx
                    .background_executor()
                    .spawn(async move {
                        render_floor_image(
                            w_px, h_px, accent, cur_energy, cur_pace, dark, sink, time,
                        )
                    })
                    .await;
                let _ = this.update_in(cx, |state, window, cx| {
                    state.pending = None;
                    state.rendered = Some(rendered_params);
                    state.last_tick = animate.then_some(now);
                    state.time = time;
                    state.smoothed_energy = cur_energy;
                    state.smoothed_pace = cur_pace;
                    if let Some(old) = state.image.replace(image) {
                        let _ = window.drop_image(old);
                    }
                    cx.notify();
                });
            }));
        }
        state.image.clone()
    });
    let Some(image) = image else { return };

    // Inset the sampled sub-tile by ~2 texels on every side so DirectX's
    // bilinear sampler stays strictly inside our own tile and never bleeds
    // pixels from neighboring sprites in GPUI's shared sprite atlas (which
    // otherwise shows up as a 1px hairline along the top edge).
    let pad_x = px((w_px / FIXED_BUF_W as f32) * 2.0);
    let pad_y = px((h_px / FIXED_BUF_H as f32) * 2.0);
    let image_bounds = Bounds::new(
        point(bounds.origin.x - pad_x, bounds.origin.y - pad_y),
        size(
            bounds.size.width + pad_x * 2.0,
            bounds.size.height + pad_y * 2.0,
        ),
    );
    // Clip to the chat pane's inner bottom rounded corners (`PANE_RADIUS - 1px`
    // border) since GPUI's `overflow_hidden` clips to a rectangle only.
    let bottom_radius = PANE_RADIUS - px(1.);
    let corners = Corners {
        top_left: px(0.),
        top_right: px(0.),
        bottom_right: bottom_radius,
        bottom_left: bottom_radius,
    };
    let _ = window.paint_image(bounds, image_bounds, corners, image, 0, false);
}

/// Harmonious optical color palette derived from the active theme accent.
#[derive(Clone, Copy)]
struct OpticalPalette {
    base_a: [f32; 3],
    base_b: [f32; 3],
    prism: [[f32; 3]; 4],
    sheen: [f32; 3],
    dark: bool,
}

impl OpticalPalette {
    fn from_accent(accent: Hsla, dark: bool) -> Self {
        let h = accent.h.rem_euclid(1.);
        let achromatic = accent.s < 0.22;

        if dark {
            if achromatic {
                Self {
                    base_a: [0.34, 0.40, 0.56],
                    base_b: [0.54, 0.60, 0.74],
                    prism: [
                        [0.44, 0.52, 0.68],
                        [0.62, 0.68, 0.80],
                        [0.52, 0.56, 0.72],
                        [0.72, 0.78, 0.88],
                    ],
                    sheen: [0.80, 0.85, 0.94],
                    dark: true,
                }
            } else {
                // Deep nocturnal optical base + refined prismatic dispersion
                // tightly harmonized around the user's accent hue.
                let s_base = accent.s.clamp(0.42, 0.70);
                let s_prism = (accent.s * 1.02).clamp(0.50, 0.80);
                Self {
                    base_a: hsl_to_rgb((h - 0.06).rem_euclid(1.), s_base * 0.86, 0.40),
                    base_b: hsl_to_rgb((h + 0.03).rem_euclid(1.), s_base, 0.52),
                    prism: [
                        hsl_to_rgb((h - 0.085).rem_euclid(1.), s_prism * 0.94, 0.54),
                        hsl_to_rgb(h, s_prism, 0.60),
                        hsl_to_rgb((h + 0.065).rem_euclid(1.), s_prism * 0.92, 0.58),
                        hsl_to_rgb((h - 0.035).rem_euclid(1.), s_prism * 0.74, 0.66),
                    ],
                    sheen: hsl_to_rgb(
                        (h - 0.02).rem_euclid(1.),
                        (s_prism * 0.55).clamp(0.25, 0.55),
                        0.78,
                    ),
                    dark: true,
                }
            }
        } else if achromatic {
            Self {
                base_a: [0.36, 0.43, 0.56],
                base_b: [0.50, 0.57, 0.69],
                prism: [
                    [0.38, 0.45, 0.59],
                    [0.48, 0.55, 0.68],
                    [0.54, 0.60, 0.72],
                    [0.43, 0.51, 0.64],
                ],
                sheen: [0.82, 0.87, 0.94],
                dark: false,
            }
        } else {
            // Airy crystal-porcelain tint in light mode: luminous, soft, spotless.
            let s_ink = accent.s.clamp(0.48, 0.76);
            Self {
                base_a: hsl_to_rgb((h - 0.055).rem_euclid(1.), s_ink * 0.88, 0.50),
                base_b: hsl_to_rgb((h + 0.035).rem_euclid(1.), s_ink * 0.94, 0.58),
                prism: [
                    hsl_to_rgb((h - 0.08).rem_euclid(1.), s_ink * 0.92, 0.52),
                    hsl_to_rgb(h, s_ink, 0.55),
                    hsl_to_rgb((h + 0.06).rem_euclid(1.), s_ink * 0.90, 0.56),
                    hsl_to_rgb((h - 0.03).rem_euclid(1.), s_ink * 0.74, 0.62),
                ],
                sheen: hsl_to_rgb(h, (s_ink * 0.42).clamp(0.20, 0.42), 0.84),
                dark: false,
            }
        }
    }

    fn eval_base(&self, phase: f32) -> [f32; 3] {
        let f = 0.5 + 0.5 * (phase * TAU).sin();
        if self.dark {
            lmix(self.base_a, self.base_b, f)
        } else {
            mix3(self.base_a, self.base_b, f)
        }
    }

    fn eval_prism(&self, phase: f32) -> [f32; 3] {
        let p = (phase - phase.floor()) * 4.;
        let i = (p.floor() as usize) & 3;
        let f = smoothstep01(p - p.floor());
        let a = self.prism[i];
        let b = self.prism[(i + 1) & 3];
        if self.dark {
            lmix(a, b, f)
        } else {
            mix3(a, b, f)
        }
    }
}

/// Rasterizes the optical horizon ground into a straight-alpha BGRA8 `RenderImage`.
#[allow(clippy::too_many_arguments)]
fn render_floor_image(
    logical_w: f32,
    logical_h: f32,
    accent: Hsla,
    energy: f32,
    pace: f32,
    dark: bool,
    sink: f32,
    time: FloorTime,
) -> Arc<RenderImage> {
    let (w, h) = (FIXED_BUF_W, FIXED_BUF_H);
    let pal = OpticalPalette::from_accent(accent, dark);
    let bgra = rasterize_floor_bgra(w, h, logical_w, logical_h, pal, energy, pace, sink, time);
    let buffer = RgbaImage::from_raw(w, h, bgra).expect("valid floor BGRA buffer");
    Arc::new(RenderImage::new([Frame::new(buffer)]))
}

/// Per-column precomputed wave signals (saves 100x redundant noise calls).
#[derive(Clone, Copy, Default)]
struct ColumnWave {
    cu: f32,
    jut: f32,
    gust: f32,
    dx: f32,
    edge_x: f32,
    x_q: f32,
    gx0: usize,
    fx: f32,
}

#[allow(clippy::too_many_arguments)]
fn rasterize_floor_bgra(
    w: u32,
    h: u32,
    logical_w: f32,
    logical_h: f32,
    pal: OpticalPalette,
    energy: f32,
    pace: f32,
    sink: f32,
    time: FloorTime,
) -> Vec<u8> {
    let t = time.elapsed as f32;
    let energized = time.energized as f32;
    let pace_energized = time.pace_energized as f32;
    let breath_t = time.breath_run as f32;
    let run_t = time.wave_run as f32;
    let wu = w as usize;
    let hu = h as usize;
    let inv_w = 1. / w as f32;
    let inv_h = 1. / h as f32;
    let energy = energy.clamp(0., 1.);
    let pace = pace.clamp(0., 1.);
    let sink = sink.clamp(0., 1.);
    let dark = pal.dark;

    // Organic breathing curves:
    // - At rest: slow, barely-perceptible ~7s breathing.
    // - Running: deep, living multi-harmonic inhale/exhale whose tempo and
    //   swell depth scale smoothly with live `tokens/s` (`pace`).
    let idle_breath = 0.5 + 0.5 * (t * 0.92).sin();
    let b1 = 0.5 + 0.5 * (breath_t * 2.25).sin();
    let b2 = 0.5 + 0.5 * (breath_t * 1.34 + 1.15).sin();
    let run_breath = (0.68 * b1 + 0.32 * b2).powf(1.20);
    let breath_presence = lerp(
        0.93 + 0.14 * idle_breath,
        lerp(0.76 + 0.48 * run_breath, 0.62 + 0.78 * run_breath, pace),
        energy,
    );
    let breath_reach = lerp(
        0.02 * (idle_breath - 0.5),
        (0.12 + 0.10 * pace) * (run_breath - 0.30),
        energy,
    );
    let breath_wave = lerp(
        1.0,
        lerp(0.84 + 0.32 * run_breath, 0.70 + 0.62 * run_breath, pace),
        energy,
    );

    // 1. Precompute per-column organic wave silhouette & random running swells.
    //    At rest: calm, gentle, shallow drift.
    //    Running: multi-scale FBM turbulence + wandering energy gusts driven by `pace`.
    let cw = wu.div_ceil(CLOUD_STEP) + 2;
    let ch = hu.div_ceil(CLOUD_STEP) + 2;
    let mut cols = vec![ColumnWave::default(); wu];
    let calm_t = t * 0.40;
    for (x, slot) in cols.iter_mut().enumerate() {
        let uv_x = (x as f32 + 0.5) * inv_w;
        let dx = (uv_x - 0.5).abs();
        let edge_x = smoothstep(0.0, 0.08, uv_x) * (1. - smoothstep(0.92, 1.0, uv_x));
        let x_q = uv_x + 0.055 * (uv_x * TAU).sin();
        let gx_f = x as f32 / CLOUD_STEP as f32;
        let gx0 = (gx_f as usize).min(cw - 2);
        let fx = gx_f - gx0 as f32;
        let w_a = (uv_x * 4.6 - calm_t * 1.10).sin();
        let w_b = (uv_x * 7.8 + calm_t * 0.74 + 1.4).sin();
        let cu_calm = 0.5 + 0.22 * w_a + 0.13 * w_b;
        let jut_calm = (w_a * 0.62 + w_b * 0.38) * 0.13
            + (fbm3(uv_x * 2.4 + calm_t * 0.20, calm_t * 0.14) - 0.5) * 0.18;

        let (cu, jut, gust) = if energy > 0.001 {
            // Irregular multi-scale noise swells drifting in opposing directions.
            let n_big = fbm3(uv_x * 3.5 + run_t * 0.48, run_t * 0.40) - 0.5;
            let n_mid = fbm3(uv_x * 7.4 - run_t * 0.70, run_t * 0.54 + 4.3) - 0.5;
            let n_gust = fbm3(uv_x * 2.0 - run_t * 0.30, run_t * 0.46 + 11.7);
            let chop = (uv_x * 10.6 - run_t * 1.85).sin() * (uv_x * 6.3 + run_t * 1.38 + 0.8).sin();
            let pace_gain = 0.72 + 0.52 * pace;
            let g_env = (0.38 + 1.12 * smoothstep(0.22, 0.82, n_gust)) * breath_wave * pace_gain;
            let turb_val = (n_big * 1.35 + n_mid * 0.68 + chop * (0.18 + 0.14 * pace)) * g_env;
            let jut_run = jut_calm * 1.2 + turb_val * 0.92;
            let cu_run = (cu_calm + (0.28 + 0.58 * n_big + 0.26 * chop) * g_env).clamp(0.15, 1.65);
            (
                lerp(cu_calm, cu_run, energy),
                lerp(jut_calm, jut_run, energy),
                lerp(0.25, g_env, energy),
            )
        } else {
            (cu_calm, jut_calm, 0.25)
        };

        *slot = ColumnWave {
            cu,
            jut,
            gust,
            dx,
            edge_x,
            x_q,
            gx0,
            fx,
        };
    }

    // 2. Coarse 2D grid for low-frequency, domain-warped volumetric mist and
    //    prismatic hue drift. Vertically stretched so the glow flows as one
    //    continuous sheet without horizontal striping or dark pockets.
    let mut cloud_n = vec![0_f32; cw * ch];
    let mut prism_n = vec![0_f32; cw * ch];
    let aspect = (logical_w / logical_h.max(1.)).clamp(1.6, 8.0);
    let flow_t = t * 0.14 + 0.20 * energized + 0.30 * pace_energized;
    for gy in 0..ch {
        let uv_y = (1. - (gy * CLOUD_STEP) as f32 * inv_h).clamp(0., 1.);
        let py = (uv_y - 0.5) * 0.62;
        for gx in 0..cw {
            let uv_x = ((gx * CLOUD_STEP) as f32 * inv_w).clamp(0., 1.);
            let px = (uv_x - 0.5) * aspect * 0.52;

            let warp_x = fbm3(px * 1.50 + flow_t, py * 1.20) - 0.5;
            let warp_y = fbm3(px * 1.50 + 3.1, py * 1.20 - flow_t * 0.75) - 0.5;
            let qx = px + 0.22 * warp_x;
            let qy = py + 0.16 * warp_y;

            let idx = gy * cw + gx;
            cloud_n[idx] = fbm3(qx * 2.1 + flow_t, qy * 1.5 + flow_t * 0.45);
            prism_n[idx] = fbm3(qx * 1.6 + flow_t * 0.4, qy * 1.2 - flow_t * 0.45);
        }
    }

    // 3. Per-pixel optical horizon synthesis (BGRA8 straight alpha).
    let mut out = vec![0_u8; wu * hu * 4];
    // Keep the mist as a pure, unbroken oval cloud while floating (`sink == 0`)
    // and as its rounded lower belly first sinks into the pane's bottom edge.
    // Only blend in the horizon floor once the cloud's core is already settling
    // onto the bottom edge (`sink > 0.45`), preventing any mid-air straight cut.
    let floor_weight = smoothstep(0.45, 1.0, sink);
    let ellipse_weight = 1. - floor_weight;
    let denom = 2.0 - sink;
    let ellipse_cy_uv = 0.96 * (1.0 - sink) / denom;
    let ellipse_ry_uv = 0.92 / denom;
    let dome_ry =
        (0.48 + 0.22 * energy + 0.14 * pace * energy + breath_reach * 0.85).clamp(0.30, 0.88);
    let stretch = 0.44 + 0.34 * energy + 0.26 * pace * energy;
    let presence_base = if dark {
        0.46 + 0.36 * energy + 0.18 * pace * energy
    } else {
        0.34 + 0.24 * energy + 0.14 * pace * energy
    };
    let presence =
        presence_base * breath_presence * lerp(1.0, if dark { 1.10 } else { 1.32 }, ellipse_weight);
    let e_prism = if dark {
        0.34 + 0.34 * energy + 0.20 * pace * energy
    } else {
        0.32 + 0.28 * energy + 0.18 * pace * energy
    };
    let breath_bloom = 1. + (0.24 + 0.14 * pace) * (run_breath - 0.35) * energy;
    let dp_ox = (t * 1.7).fract() * 37.;
    let dp_oy = (t * 1.7).fract() * 19.;

    for py in 0..hu {
        // Keep a 2-texel transparent margin at the top and a 1-texel atlas
        // guard on the very last row (never sampled thanks to the 2-texel
        // sub-tile inset). When floating (`sink == 0`), the ellipse itself
        // dissolves to 0 before `py = hu - 2` without any abrupt cutoff.
        if py < 2 || py + 1 >= hu {
            continue;
        }
        let uv_y = 1. - (py as f32 + 0.5) * inv_h;
        // Soft safety guard near the very top edge so even peak turbulent
        // waves dissolve smoothly before reaching the box boundary.
        let floor_top_guard = 1. - smoothstep(0.78, 0.96, uv_y);
        let ey = (uv_y - ellipse_cy_uv) / ellipse_ry_uv;
        let ey2 = ey * ey;
        let has_floor = floor_weight > 0.001 && floor_top_guard > 0.0005;
        let has_ellipse = ellipse_weight > 0.001 && ey2 < 1.0;
        if !has_floor && !has_ellipse {
            continue;
        }

        // Coarse bilinear row indices.
        let gy_f = py as f32 / CLOUD_STEP as f32;
        let gy0 = (gy_f as usize).min(ch - 2);
        let fy = gy_f - gy0 as f32;
        let crow0 = gy0 * cw;
        let crow1 = (gy0 + 1) * cw;

        let row_off = py * wu * 4;
        for (px, &col) in cols.iter().enumerate().take(wu.saturating_sub(2)).skip(2) {
            // Shape the docked horizon glow as a true convex half-ellipse dome
            // anchored at bottom-center (`dx = 0, uv_y = 0`) with organic wave
            // modulation, so the upper crown arches gently above the composer
            // instead of hitting a flat horizontal ceiling.
            let floor_contrib = if has_floor {
                let ex = col.dx / 0.49;
                let ex2 = ex * ex;
                if ex2 < 1.0 && col.edge_x > 0.0005 {
                    let col_scale = (1.0 - 0.34 * stretch * col.jut).clamp(0.64, 1.48);
                    let col_ry = (dome_ry * col_scale).clamp(0.28, 0.95);
                    let dome_ey = uv_y / col_ry;
                    let r2 = ex2 + dome_ey * dome_ey;
                    if r2 < 1.0 {
                        let r = r2.sqrt();
                        (0.72 * (-r2 * (2.25 + 0.35 * energy)).exp() + 0.28 / (1.0 + 2.6 * r2))
                            * (1. - smoothstep(0.42, 1.0, r))
                            * (0.76 + 0.38 * col.cu)
                            * col.edge_x
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            };

            // True smooth convex oval halo when centered in the landing state
            // and while gliding downward into the bottom edge (zero concave
            // dark dips, dissolving smoothly to 0 before all outer edges).
            let ellipse_contrib = if has_ellipse {
                let ex = col.dx / 0.47;
                let r2 = ex * ex + ey2;
                if r2 < 1.0 {
                    let r = r2.sqrt();
                    (-r2 * 2.15).exp() * (1. - smoothstep(0.40, 1.0, r)) * col.edge_x
                } else {
                    0.0
                }
            } else {
                0.0
            };

            if floor_contrib * floor_top_guard * floor_weight + ellipse_contrib * ellipse_weight
                < 0.001
            {
                continue;
            }

            // Bilinear lookup of smooth domain-warped mist & prismatic hue field.
            let n = bilerp(
                cloud_n[crow0 + col.gx0],
                cloud_n[crow0 + col.gx0 + 1],
                cloud_n[crow1 + col.gx0],
                cloud_n[crow1 + col.gx0 + 1],
                col.fx,
                fy,
            );
            let pn = bilerp(
                prism_n[crow0 + col.gx0],
                prism_n[crow0 + col.gx0 + 1],
                prism_n[crow1 + col.gx0],
                prism_n[crow1 + col.gx0 + 1],
                col.fx,
                fy,
            );

            // Keep density modulation subtle so the mist shimmers organically
            // while remaining one continuous gradient without layered troughs.
            let mist_mod = 0.90 + 0.18 * n;
            let fd_floor_raw = if floor_contrib > 0.0 {
                (1. - (-1.85 * floor_contrib * mist_mod).exp()) * 1.13
            } else {
                0.0
            };
            let fd_ellipse = if ellipse_contrib > 0.0 {
                (1. - (-1.85 * ellipse_contrib * mist_mod).exp()) * 1.13
            } else {
                0.0
            };
            let fd = fd_floor_raw * floor_top_guard * floor_weight + fd_ellipse * ellipse_weight;
            if fd <= 0.001 {
                continue;
            }
            let hot = 0.68
                * (smoothstep(0.55, 1.0, fd_floor_raw) * floor_weight
                    + smoothstep(0.55, 1.0, fd_ellipse) * ellipse_weight);

            // Optical base + prismatic dispersion colors (Obsidian Prism recipe).
            let base_phase = col.x_q * 0.80 + t * 0.09 + 0.16 * pn;
            let prism_phase = col.x_q * 0.90
                - (t * 0.09 + 0.07 * energized + 0.12 * pace_energized)
                + 0.28 * pn
                + 0.08 * uv_y * floor_weight
                + 0.10 * col.jut * floor_weight;
            let base_col = pal.eval_base(base_phase);
            let prism_col = pal.eval_prism(prism_phase);

            let (mut rgb, out_alpha) = if dark {
                let blended = lmix(base_col, prism_col, smoothstep01(e_prism));
                let boost = (1.14
                    + 0.24 * smoothstep(-0.22, 0.26, -col.jut) * col.gust * floor_weight
                    + 0.30 * hot * (0.45 + 0.55 * energy))
                    * (0.94 + 0.24 * energy)
                    * breath_bloom;
                let mut fl = [
                    blended[0] * blended[0] * boost,
                    blended[1] * blended[1] * boost,
                    blended[2] * blended[2] * boost,
                ];
                for ch in &mut fl {
                    *ch /= 1. + 0.26 * *ch;
                }
                let base_rgb = [
                    fl[0].max(0.).sqrt().clamp(0., 1.),
                    fl[1].max(0.).sqrt().clamp(0., 1.),
                    fl[2].max(0.).sqrt().clamp(0., 1.),
                ];
                // Continuous pearlescent core lift (monotonically fades upward).
                let rgb = lmix(
                    base_rgb,
                    pal.sheen,
                    (hot * (0.18 + 0.14 * run_breath * energy)).clamp(0., 0.32),
                );
                let a = (fd * 0.66 * presence).clamp(0., 0.84);
                (rgb, a)
            } else {
                // Silky frosted-crystal light mode: pure airy tint with soft
                // pearlescent core lift (no dark spots or horizontal banding).
                let mix_w = ((0.40 + 0.44 * e_prism)
                    * (0.58 + 0.42 * smoothstep(-0.24, 0.28, -col.jut)))
                .clamp(0., 0.88);
                let ink = mix3(base_col, prism_col, mix_w);
                let sheen_w = (hot * (0.22 + 0.14 * energy)).clamp(0., 0.36);
                let rgb = mix3(ink, pal.sheen, sheen_w);
                let a = (fd * 0.54 * presence).clamp(0., 0.68);
                (rgb, a)
            };

            if out_alpha <= 0.001 {
                continue;
            }

            // Ultra-subtle IGN anti-banding dither (invisible to the eye, stops 8-bit steps).
            let dpx = px as f32 + dp_ox;
            let dpy = py as f32 + dp_oy;
            let d_f = smoothstep(0.001, 0.015, out_alpha);
            let d0 = ign(dpx, dpy) - ign(dpy + 11.3, dpx + 27.1);
            let d1 = ign(dpx + 17.1, dpy + 31.7) - ign(dpy + 43.9, dpx + 7.3);
            let d2 = ign(dpx + 53.3, dpy + 13.9) - ign(dpy + 29.7, dpx + 61.1);
            let final_a = (out_alpha + d0 * (0.55 / 255.) * d_f).clamp(0., 1.);
            rgb[0] = (rgb[0] + d0 * (0.75 / 255.) * d_f).clamp(0., 1.);
            rgb[1] = (rgb[1] + d1 * (0.75 / 255.) * d_f).clamp(0., 1.);
            rgb[2] = (rgb[2] + d2 * (0.75 / 255.) * d_f).clamp(0., 1.);

            let i = row_off + px * 4;
            out[i] = (rgb[2] * 255. + 0.5) as u8;
            out[i + 1] = (rgb[1] * 255. + 0.5) as u8;
            out[i + 2] = (rgb[0] * 255. + 0.5) as u8;
            out[i + 3] = (final_a * 255. + 0.5) as u8;
        }
    }

    out
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn bilerp(v00: f32, v10: f32, v01: f32, v11: f32, fx: f32, fy: f32) -> f32 {
    lerp(lerp(v00, v10, fx), lerp(v01, v11, fx), fy)
}

#[inline]
fn smoothstep01(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    smoothstep01((x - edge0) / (edge1 - edge0))
}

#[inline]
fn mix3(a: [f32; 3], b: [f32; 3], f: f32) -> [f32; 3] {
    let f = f.clamp(0., 1.);
    [
        a[0] + (b[0] - a[0]) * f,
        a[1] + (b[1] - a[1]) * f,
        a[2] + (b[2] - a[2]) * f,
    ]
}

/// Gamma-correct linear-space RGB blend (keeps prism transitions luminous).
#[inline]
fn lmix(a: [f32; 3], b: [f32; 3], f: f32) -> [f32; 3] {
    let f = f.clamp(0., 1.);
    [
        (a[0] * a[0] * (1. - f) + b[0] * b[0] * f).max(0.).sqrt(),
        (a[1] * a[1] * (1. - f) + b[1] * b[1] * f).max(0.).sqrt(),
        (a[2] * a[2] * (1. - f) + b[2] * b[2] * f).max(0.).sqrt(),
    ]
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.);
    let s = s.clamp(0., 1.);
    let l = l.clamp(0., 1.);
    let c = (1. - (2. * l - 1.).abs()) * s;
    let x = c * (1. - ((h * 6.).rem_euclid(2.) - 1.).abs());
    let m = l - c * 0.5;
    let (r, g, b) = match (h * 6.).floor() as i32 {
        0 => (c, x, 0.),
        1 => (x, c, 0.),
        2 => (0., c, x),
        3 => (0., x, c),
        4 => (x, 0., c),
        _ => (c, 0., x),
    };
    [
        (r + m).clamp(0., 1.),
        (g + m).clamp(0., 1.),
        (b + m).clamp(0., 1.),
    ]
}

#[inline]
fn hash2(x: f32, y: f32) -> f32 {
    let x = x * 123.34;
    let y = y * 456.21;
    let mut px = x - x.floor();
    let mut py = y - y.floor();
    let d = px * (px + 45.32) + py * (py + 45.32);
    px += d;
    py += d;
    (px * py).fract()
}

/// Interleaved Gradient Noise (for silky 8-bit anti-banding dithering).
#[inline]
fn ign(x: f32, y: f32) -> f32 {
    // All dither coordinates are nonnegative, so a fractional part suffices.
    let inner = (x * 0.067_110_56 + y * 0.005_837_15).fract();
    (52.982_918 * inner).fract()
}

#[inline]
fn value_noise2(x: f32, y: f32) -> f32 {
    let ix = x.floor();
    let iy = y.floor();
    let fx = x - ix;
    let fy = y - iy;
    let ux = fx * fx * (3. - 2. * fx);
    let uy = fy * fy * (3. - 2. * fy);
    let a = hash2(ix, iy);
    let b = hash2(ix + 1., iy);
    let c = hash2(ix, iy + 1.);
    let d = hash2(ix + 1., iy + 1.);
    lerp(lerp(a, b, ux), lerp(c, d, ux), uy)
}

/// Three-octave 2D FBM in `[0, 1]`.
fn fbm3(mut x: f32, mut y: f32) -> f32 {
    let mut v = 0.0625_f32;
    let mut a = 0.5_f32;
    for _ in 0..3 {
        v += a * value_noise2(x, y);
        x = x * 2.03 + 17.1;
        y = y * 2.03 + 17.1;
        a *= 0.5;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn sample_time(seconds: f32, energy: f32, pace: f32) -> FloorTime {
        let mut time = FloorTime::default();
        time.advance(Duration::from_secs_f32(seconds), energy, pace);
        time
    }

    #[gpui::test]
    fn input_repaints_do_not_advance_the_floor_deadline(cx: &mut gpui::TestAppContext) {
        struct FloorView {
            cache: Entity<FloorCache>,
            energy: f32,
            pace: f32,
        }
        impl Render for FloorView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                floor_canvas(
                    self.cache.clone(),
                    hsla(0.6, 0.7, 0.5, 1.),
                    self.energy,
                    self.pace,
                    true,
                    true,
                    1.,
                )
            }
        }

        for (energy, pace, interval) in [(0., 0., 100), (1., 0.5, 42)] {
            let window = cx.open_window(size(px(480.), px(200.)), |_, cx| FloorView {
                cache: cx.new(|_| FloorCache::default()),
                energy,
                pace,
            });
            cx.run_until_parked();
            let image_id = |cx: &gpui::TestAppContext| {
                window
                    .read_with(cx, |view, cx| {
                        view.cache.read(cx).image.as_ref().unwrap().id
                    })
                    .unwrap()
            };
            let first = image_id(cx);
            for _ in 0..3 {
                cx.executor().advance_clock(Duration::from_millis(10));
                window.update(cx, |_, _, cx| cx.notify()).unwrap();
                cx.run_until_parked();
                assert_eq!(image_id(cx), first);
            }
            cx.executor()
                .advance_clock(Duration::from_millis(interval - 25));
            cx.run_until_parked();
            assert_ne!(image_id(cx), first);
        }
    }

    #[::core::prelude::v1::test]
    fn changing_energy_only_advances_waves_by_the_frame_delta() {
        let mut time = sample_time(3600., 0., 0.);
        time.advance(Duration::from_millis(16), 0.5, 1.0);
        assert!((time.energized - 0.008).abs() < 1e-9);
        assert!((time.pace_energized - 0.008).abs() < 1e-9);
        time.advance(Duration::from_millis(16), 0., 0.);
        assert!((time.energized - 0.008).abs() < 1e-9);
        assert!((time.pace_energized - 0.008).abs() < 1e-9);
    }

    #[::core::prelude::v1::test]
    fn tokens_per_sec_mapping_is_monotonic_and_separates_speed_tiers() {
        assert_eq!(tokens_per_sec_to_pace(0.0), 0.0);
        assert_eq!(tokens_per_sec_to_pace(-10.0), 0.0);
        assert_eq!(tokens_per_sec_to_pace(f32::NAN), 0.0);

        let slow = tokens_per_sec_to_pace(15.0);
        let medium = tokens_per_sec_to_pace(55.0);
        let fast = tokens_per_sec_to_pace(120.0);
        let peak = tokens_per_sec_to_pace(240.0);
        assert!(slow > 0.15 && slow < 0.35, "slow={slow}");
        assert!(medium > slow + 0.20 && medium < 0.70, "medium={medium}");
        assert!(fast > medium + 0.15 && fast < 0.95, "fast={fast}");
        assert_eq!(peak, 1.0);

        assert_eq!(floor_drive(false, 120.0), (0.0, 0.0));
        let (standby_e, standby_p) = floor_drive(true, 0.0);
        let (fast_e, fast_p) = floor_drive(true, 120.0);
        assert!(standby_e > 0.25 && standby_e < 0.45);
        assert_eq!(standby_p, 0.0);
        assert!(fast_e > standby_e + 0.40 && fast_p > 0.75);
    }

    #[::core::prelude::v1::test]
    fn faster_token_throughput_intensifies_glow_and_motion() {
        let pal = OpticalPalette::from_accent(rgb(0x7aa2f7).into(), true);
        let (w, h) = (240_u32, 80_u32);
        let (standby_e, standby_p) = floor_drive(true, 0.0);
        let (fast_e, fast_p) = floor_drive(true, 150.0);

        let standby_a = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            standby_e,
            standby_p,
            1.0,
            sample_time(3.0, standby_e, standby_p),
        );
        let standby_b = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            standby_e,
            standby_p,
            1.0,
            sample_time(3.8, standby_e, standby_p),
        );
        let fast_a = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            fast_e,
            fast_p,
            1.0,
            sample_time(3.0, fast_e, fast_p),
        );
        let fast_b = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            fast_e,
            fast_p,
            1.0,
            sample_time(3.8, fast_e, fast_p),
        );

        let mean_alpha = |buf: &[u8]| -> f32 {
            buf.as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[3] as f32)
                .sum::<f32>()
                / (w * h) as f32
        };
        let frame_delta = |a: &[u8], b: &[u8]| -> f32 {
            a.as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0.iter())
                .map(|(p, q)| (p[3] as f32 - q[3] as f32).abs())
                .sum::<f32>()
                / (w * h) as f32
        };

        assert!(
            mean_alpha(&fast_a) > mean_alpha(&standby_a) * 1.35,
            "high tok/s glow ({}) should be noticeably richer than standby ({})",
            mean_alpha(&fast_a),
            mean_alpha(&standby_a)
        );
        assert!(
            frame_delta(&fast_a, &fast_b) > frame_delta(&standby_a, &standby_b) * 1.8,
            "high tok/s wave motion ({}) should be significantly livelier than standby ({})",
            frame_delta(&fast_a, &fast_b),
            frame_delta(&standby_a, &standby_b)
        );
    }

    #[::core::prelude::v1::test]
    fn fbm_stays_bounded_and_smooth() {
        let mut prev = fbm3(0.2, 0.7);
        for k in 1..2000 {
            let x = k as f32 * 0.015;
            let v = fbm3(x, 0.7 + 0.3 * x);
            assert!((0. ..=1.05).contains(&v), "fbm out of range: {v}");
            assert!((v - prev).abs() < 0.08, "fbm discontinuity at x={x}");
            prev = v;
        }
    }

    #[::core::prelude::v1::test]
    fn outer_edges_dissolve_completely_to_transparent() {
        let pal = OpticalPalette::from_accent(rgb(0xbeb7ff).into(), true);
        let (w, h) = (240_u32, 80_u32);
        let bgra = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            1.0,
            1.0,
            1.0,
            sample_time(3.7, 1.0, 1.0),
        );
        let alpha = |x: u32, y: u32| bgra[((y * w + x) * 4 + 3) as usize];

        for x in 0..w {
            assert_eq!(alpha(x, 0), 0, "top edge must be transparent at x={x}");
            assert!(alpha(x, 2) <= 4, "near-top should fade cleanly at x={x}");
        }
        for y in 0..h {
            assert_eq!(alpha(0, y), 0, "left edge must be transparent at y={y}");
            assert_eq!(
                alpha(w - 1, y),
                0,
                "right edge must be transparent at y={y}"
            );
        }
        assert!(
            alpha(w / 2, h - 10) > 60,
            "core floor glow should be clearly visible"
        );
    }

    #[::core::prelude::v1::test]
    fn centered_mode_feathers_all_four_edges_smoothly() {
        let pal = OpticalPalette::from_accent(rgb(0x72ddbe).into(), false);
        let (w, h) = (240_u32, 100_u32);
        let bgra = rasterize_floor_bgra(
            w,
            h,
            1000.,
            360.,
            pal,
            0.0,
            0.0,
            0.0,
            sample_time(2.5, 0.0, 0.0),
        );
        let alpha = |x: u32, y: u32| bgra[((y * w + x) * 4 + 3) as usize];

        for x in 0..w {
            assert_eq!(alpha(x, 0), 0, "centered top must be transparent at x={x}");
            assert_eq!(
                alpha(x, h - 1),
                0,
                "centered bottom must be transparent at x={x}"
            );
            assert_eq!(
                alpha(x, h - 2),
                0,
                "centered sub-bottom must be transparent at x={x}"
            );
            assert!(
                alpha(x, h - 3) <= 4,
                "centered near-bottom should dissolve at x={x}"
            );
        }
        assert!(
            alpha(w / 2, h / 2) > 25,
            "centered aura core should glow behind the hero and composer"
        );
        // True convex ellipse: upper-center crown must be brighter than upper corners.
        assert!(
            alpha(w / 2, h / 4) > alpha(w / 6, h / 4),
            "centered ellipse should peak at upper center rather than dipping dark"
        );
    }

    #[::core::prelude::v1::test]
    fn descending_mist_never_clips_mid_air_and_sinks_organically() {
        let pal = OpticalPalette::from_accent(rgb(0x7aa2f7).into(), true);
        let (w, h) = (240_u32, 100_u32);

        for &viewport_h in &[600.0_f32, 800.0, 900.0, 1200.0] {
            let bottom_lift = (viewport_h - 360.0).max(0.0) * 0.50;
            let mut prev_sink = 0.0_f32;
            let mut prev_bottom = f32::MAX;
            for step in 0..=40 {
                let t = 1.0 - step as f32 / 40.0;
                let layout = compute_floor_layout(bottom_lift, viewport_h, t);
                assert!(
                    layout.bottom <= prev_bottom + 1e-4,
                    "bottom must descend monotonically at vp={viewport_h} t={t}"
                );
                assert!(
                    layout.sink + 1e-4 >= prev_sink,
                    "sink must increase monotonically at vp={viewport_h} t={t}"
                );
                if layout.bottom > 0.01 {
                    assert_eq!(
                        layout.sink, 0.0,
                        "mist must remain unsunk while floating above bottom at vp={viewport_h} t={t}"
                    );
                }
                prev_bottom = layout.bottom;
                prev_sink = layout.sink;
            }
            let docked = compute_floor_layout(bottom_lift, viewport_h, 0.0);
            assert_eq!(docked.bottom, 0.0);
            assert_eq!(docked.sink, 1.0);
        }

        // While the cloud's rounded belly first sinks past the real bottom edge
        // (`sink = 0.25`), the center gently touches the bottom while the outer
        // flanks still curve cleanly above the bottom edge (not a straight bar).
        let bgra = rasterize_floor_bgra(
            w,
            h,
            1000.,
            360.,
            pal,
            0.4,
            0.2,
            0.25,
            sample_time(1.5, 0.4, 0.2),
        );
        let alpha = |x: u32, y: u32| bgra[((y * w + x) * 4 + 3) as usize];
        assert!(
            alpha(w / 2, h - 2) > 0,
            "sinking belly center should gently meet the bottom edge"
        );
        assert_eq!(
            alpha(w / 6, h - 2),
            0,
            "outer flanks should still curve cleanly above the bottom edge during early sink"
        );
        assert!(
            alpha(w / 2, h / 2) > alpha(w / 2, h - 2),
            "cloud core should still sit above the bottom edge during early sink"
        );
    }

    #[::core::prelude::v1::test]
    fn running_state_has_stronger_presence_and_variation_than_idle() {
        let pal = OpticalPalette::from_accent(rgb(0xffad82).into(), true);
        let (w, h) = (240_u32, 80_u32);
        let idle = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            0.0,
            0.0,
            1.0,
            sample_time(4.2, 0.0, 0.0),
        );
        let run_a = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            1.0,
            1.0,
            1.0,
            sample_time(4.2, 1.0, 1.0),
        );
        let run_b = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            1.0,
            1.0,
            1.0,
            sample_time(5.4, 1.0, 1.0),
        );
        let idle_b = rasterize_floor_bgra(
            w,
            h,
            1000.,
            200.,
            pal,
            0.0,
            0.0,
            1.0,
            sample_time(5.4, 0.0, 0.0),
        );

        let mean_alpha = |buf: &[u8]| -> f32 {
            buf.as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[3] as f32)
                .sum::<f32>()
                / (w * h) as f32
        };
        let frame_delta = |a: &[u8], b: &[u8]| -> f32 {
            a.as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0.iter())
                .map(|(p, q)| (p[3] as f32 - q[3] as f32).abs())
                .sum::<f32>()
                / (w * h) as f32
        };

        assert!(
            mean_alpha(&run_a) > mean_alpha(&idle) * 1.6,
            "running presence should be noticeably richer than idle"
        );
        assert!(
            frame_delta(&run_a, &run_b) > frame_delta(&idle, &idle_b) * 2.5,
            "running wave fluctuation should be much stronger than idle"
        );
    }

    #[::core::prelude::v1::test]
    fn running_breath_oscillates_noticeably_while_idle_stays_calm() {
        let pal = OpticalPalette::from_accent(rgb(0x72ddbe).into(), false);
        let (w, h) = (180_u32, 64_u32);
        let sample_range = |energy: f32, pace: f32| {
            let mut min_a = f32::MAX;
            let mut max_a = 0_f32;
            for step in 0..16 {
                let t = step as f32 * 0.25;
                let buf = rasterize_floor_bgra(
                    w,
                    h,
                    1000.,
                    210.,
                    pal,
                    energy,
                    pace,
                    1.0,
                    sample_time(t, energy, pace),
                );
                let mean = buf
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| p[3] as f32)
                    .sum::<f32>()
                    / (w * h) as f32;
                min_a = min_a.min(mean);
                max_a = max_a.max(mean);
            }
            (min_a, max_a)
        };
        let (idle_min, idle_max) = sample_range(0.0, 0.0);
        let (run_min, run_max) = sample_range(1.0, 1.0);
        assert!(
            idle_max < idle_min * 1.25,
            "idle breathing should stay calm: {idle_min}..{idle_max}"
        );
        assert!(
            run_max > run_min * 1.65,
            "running breathing should swell strongly: {run_min}..{run_max}"
        );
    }

    #[::core::prelude::v1::test]
    fn theme_and_param_keys_stay_resize_invariant() {
        let accent: Hsla = rgb(0x72ddbe).into();
        let k1 = ThemeKey::new(true, accent);
        let k2 = ThemeKey::new(true, accent);
        assert_eq!(k1, k2);
        assert_ne!(k1, ThemeKey::new(false, accent));

        // Tiny aspect changes caused by dragging a splitter keep RenderedParams stable.
        let p_a = RenderedParams::new(0.0, 0.0, 1.0, 4.00);
        let p_b = RenderedParams::new(0.0, 0.0, 1.0, 4.08);
        assert_eq!(p_a, p_b);
        assert_ne!(p_a, RenderedParams::new(0.0, 0.0, 1.0, 5.0));
        assert_ne!(p_a, RenderedParams::new(0.0, 0.5, 1.0, 4.00));
    }

    #[::core::prelude::v1::test]
    fn docked_floor_decays_continuously_without_horizontal_banding() {
        let (w, h) = (240_u32, 96_u32);
        for dark in [true, false] {
            let pal = OpticalPalette::from_accent(rgb(0xbeb7ff).into(), dark);
            for energy in [0.0_f32, 1.0_f32] {
                for &t in &[1.2_f32, 3.7_f32, 6.4_f32] {
                    let bgra = rasterize_floor_bgra(
                        w,
                        h,
                        1200.,
                        200.,
                        pal,
                        energy,
                        energy,
                        1.0,
                        sample_time(t, energy, energy),
                    );
                    for x in (16..w - 16).step_by(8) {
                        // Moving upward from the bottom horizon (h - 2 -> 2),
                        // alpha and premultiplied luminance must fall off
                        // continuously without a trough-then-rebound band.
                        let mut prev_a = f32::MAX;
                        let mut max_rebound_a = 0.0_f32;
                        let mut prev_lum = f32::MAX;
                        let mut max_rebound_lum = 0.0_f32;
                        for y in (2..h - 1).rev() {
                            let idx = ((y * w + x) * 4) as usize;
                            let b = bgra[idx] as f32;
                            let g = bgra[idx + 1] as f32;
                            let r = bgra[idx + 2] as f32;
                            let a = bgra[idx + 3] as f32;
                            let lum = (0.299 * r + 0.587 * g + 0.114 * b) * (a / 255.0);
                            if a > prev_a {
                                max_rebound_a = max_rebound_a.max(a - prev_a);
                            }
                            if lum > prev_lum {
                                max_rebound_lum = max_rebound_lum.max(lum - prev_lum);
                            }
                            prev_a = prev_a.min(a);
                            prev_lum = prev_lum.min(lum);
                        }
                        assert!(
                            max_rebound_a <= 3.0,
                            "alpha banding rebound {max_rebound_a:.1} at dark={dark} energy={energy} t={t} x={x}"
                        );
                        assert!(
                            max_rebound_lum <= 3.0,
                            "luminance banding rebound {max_rebound_lum:.1} at dark={dark} energy={energy} t={t} x={x}"
                        );
                    }
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn docked_floor_arches_into_elliptical_dome_without_flat_top_clip() {
        let pal = OpticalPalette::from_accent(rgb(0xbeb7ff).into(), true);
        let (w, h) = (240_u32, 128_u32);
        let bgra = rasterize_floor_bgra(
            w,
            h,
            1200.,
            280.,
            pal,
            1.0,
            1.0,
            1.0,
            sample_time(1.0, 1.0, 1.0),
        );
        let alpha = |x: u32, y: u32| bgra[((y * w + x) * 4 + 3) as usize];

        // Upper-center crown must rise higher than the left/right flanks (elliptical dome, not a flat bar).
        let crown_y = h * 3 / 8; // uv_y ≈ 0.625
        let center_crown = alpha(w / 2, crown_y);
        let left_flank = alpha(w / 6, crown_y);
        let right_flank = alpha(w * 5 / 6, crown_y);
        assert!(
            center_crown > left_flank + 4 && center_crown > right_flank + 4,
            "docked floor should arch higher at center ({center_crown}) than flanks ({left_flank}, {right_flank})"
        );
        // Very top edge must still dissolve smoothly to zero without a hard cut.
        for x in 0..w {
            assert!(
                alpha(x, 2) <= 2,
                "top edge should dissolve cleanly at x={x}"
            );
        }
    }
}
