//! Ambient optical horizon ground painted beneath the main chat composer.
//!
//! Inspired by Obsidian Prism's optical horizon material: a low-profile,
//! translucent frosted-mist surface with linear-space prismatic dispersion and
//! smooth 3D perspective depth-of-field wave swells receding toward the horizon.
//! All outer edges dissolve seamlessly into the pane without hard borders or
//! aliased speckles.
//!
//! While an agent turn is running, irregular FBM-driven swells and luminous
//! crests surge organically across the 3D ground plane; at rest it settles
//! into a quiet, shallow breathing haze.

use super::*;
use image::{Frame, RgbaImage};
use std::sync::OnceLock;
use std::time::Instant;

/// Target height of the docked ground strip relative to the viewport, kept
/// compact so it frames the composer without climbing into the transcript.
const HEIGHT_FRACTION: f32 = 0.24;
const MIN_HEIGHT_PX: f32 = 136.;
const MAX_HEIGHT_PX: f32 = 216.;

/// Centered landing aura height relative to the viewport — generous enough to
/// comfortably envelop the hero icon, title, bot pills, and composer with soft
/// outer fade on all four sides.
const CENTER_HEIGHT_FRACTION: f32 = 0.72;
const MIN_CENTER_HEIGHT_PX: f32 = 480.;
const MAX_CENTER_HEIGHT_PX: f32 = 680.;

/// Fixed internal optical buffer size, decoupled from pane bounds so resizing
/// never triggers CPU rasterization or sprite-atlas uploads; hardware bilinear
/// upscaling smooths this low-frequency (`CLOUD_STEP = 4`) mist seamlessly.
const FIXED_BUF_W: u32 = 320;
const FIXED_BUF_H: u32 = 112;
const RESIZE_SETTLE_MS: u64 = 120;

/// Coarse 2D grid divisor for smooth domain-warped volumetric mist & 3D waves.
const CLOUD_STEP: usize = 4;

/// Minimum interval between CPU texture updates while running vs. idle.
const RUNNING_FRAME_MS: u64 = 33;
const IDLE_FRAME_MS: u64 = 66;

const TAU: f32 = std::f32::consts::TAU;

/// Cached GPU texture state for the ambient floor, owned by `window.use_keyed_state`
/// so old frames are immediately dropped from the GPUI sprite atlas on swap.
#[derive(Default)]
struct FloorCache {
    image: Option<Arc<RenderImage>>,
    theme_key: Option<ThemeKey>,
    rendered_params: Option<RenderedParams>,
    last_draw: Option<Instant>,
    last_width_px: Option<i32>,
    last_resize_at: Option<Instant>,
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
    center_q: u16,
    aspect_q: u16,
}

impl RenderedParams {
    fn new(energy: f32, center_mode: f32, aspect: f32) -> Self {
        Self {
            energy_q: (energy.clamp(0., 1.) * 200.).round() as u16,
            center_q: (center_mode.clamp(0., 1.) * 200.).round() as u16,
            aspect_q: (aspect.clamp(1.6, 8.0) * 4.).round() as u16,
        }
    }
}

/// Mounts the optical ambient floor inside a `relative()` chat pane.
///
/// Uses the same `dock_spring` as the composer: in the initial empty/landing
/// state (`p = 1`) it floats centered behind the hero and composer with all
/// four edges softly feathered; once the first message is sent (`p -> 0`) it
/// glides down in lockstep with the composer and settles into the low-profile
/// 3D perspective floor along the bottom edge.
#[allow(clippy::too_many_arguments)]
pub(super) fn ambient_floor(
    id: impl Into<ElementId>,
    spring_id: impl Into<ElementId>,
    dock_spring: SpringAnimation<f32>,
    bottom_lift: f32,
    viewport_h: f32,
    accent: Hsla,
    energy: f32,
    dark: bool,
    animate: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let anim_id: ElementId = id.into();
    let energy = energy.clamp(0., 1.);
    let cache =
        window.use_keyed_state("chat-ambient-floor-cache", cx, |_, _| FloorCache::default());
    let docked_h = (viewport_h * HEIGHT_FRACTION).clamp(MIN_HEIGHT_PX, MAX_HEIGHT_PX);
    let center_h =
        (viewport_h * CENTER_HEIGHT_FRACTION).clamp(MIN_CENTER_HEIGHT_PX, MAX_CENTER_HEIGHT_PX);
    // Center the landing aura around the midpoint of the composer + hero stack
    // (`bottom_lift + 145px`) so it wraps generously above the hero icon and
    // below the composer.
    let center_bottom = (bottom_lift + 145. - center_h * 0.5).max(0.);

    div()
        .absolute()
        .left_0()
        .right_0()
        .with_spring(spring_id, dock_spring, move |el, p| {
            let t = p.clamp(0., 1.);
            let cur_bottom = center_bottom * t;
            let cur_h = lerp(docked_h, center_h, t);
            let inner = div().size_full();
            let cache_for_child = cache.clone();
            let child = if animate {
                let target_fps = if energy > 0.015 { 30. } else { 15. };
                inner
                    .with_animation(
                        anim_id.clone(),
                        Animation::new(Duration::from_secs(8))
                            .repeat()
                            .with_max_fps(target_fps),
                        move |el, _| {
                            el.child(floor_canvas(
                                cache_for_child.clone(),
                                accent,
                                energy,
                                dark,
                                true,
                                t,
                            ))
                        },
                    )
                    .into_any_element()
            } else {
                inner
                    .child(floor_canvas(
                        cache_for_child,
                        accent,
                        energy,
                        dark,
                        false,
                        t,
                    ))
                    .into_any_element()
            };
            el.bottom(px(cur_bottom)).h(px(cur_h)).child(child)
        })
        .into_any_element()
}

/// Monotonic seconds since first paint so noise fields drift smoothly without
/// loop seams or jumps when `energy` transitions.
fn clock() -> f32 {
    static START: OnceLock<Instant> = OnceLock::new();
    (START.get_or_init(Instant::now).elapsed().as_secs_f64() % 86_400.) as f32
}

fn floor_canvas(
    cache: Entity<FloorCache>,
    accent: Hsla,
    energy: f32,
    dark: bool,
    animate: bool,
    center_mode: f32,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            paint_floor(
                bounds,
                &cache,
                accent,
                energy,
                dark,
                animate,
                center_mode,
                window,
                cx,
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
    dark: bool,
    animate: bool,
    center_mode: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let w_px = f32::from(bounds.size.width);
    let h_px = f32::from(bounds.size.height);
    if w_px < 60. || h_px < 40. {
        return;
    }

    let center_mode = center_mode.clamp(0., 1.);
    let cur_w = w_px.round() as i32;
    let aspect = (w_px / h_px.max(1.)).clamp(1.6, 8.0);
    let theme_key = ThemeKey::new(dark, accent);
    let params = RenderedParams::new(energy, center_mode, aspect);
    let now = Instant::now();
    let frame_gap = Duration::from_millis(if energy > 0.015 {
        RUNNING_FRAME_MS
    } else {
        IDLE_FRAME_MS
    });

    let mut old_image: Option<Arc<RenderImage>> = None;
    let image = cache.update(cx, |state, _| {
        if state.last_width_px.is_some_and(|prev| prev != cur_w) {
            state.last_resize_at = Some(now);
        }
        state.last_width_px = Some(cur_w);
        let hard_miss = state.image.is_none() || state.theme_key != Some(theme_key);
        let actively_resizing = state.last_resize_at.is_some_and(|t| {
            now.saturating_duration_since(t) < Duration::from_millis(RESIZE_SETTLE_MS)
        });
        let params_dirty = state.rendered_params != Some(params);
        let due = !actively_resizing
            && (animate || params_dirty)
            && state
                .last_draw
                .is_none_or(|prev| now.saturating_duration_since(prev) >= frame_gap);
        if hard_miss || due {
            let t = clock();
            let next = render_floor_image(
                FIXED_BUF_W,
                FIXED_BUF_H,
                w_px,
                h_px,
                accent,
                energy,
                dark,
                center_mode,
                t,
            );
            old_image = state.image.replace(next.clone());
            state.theme_key = Some(theme_key);
            state.rendered_params = Some(params);
            state.last_draw = Some(now);
            next
        } else {
            state.image.clone().expect("cached floor image")
        }
    });

    if let Some(old) = old_image {
        let _ = window.drop_image(old);
    }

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
        let p = phase.rem_euclid(1.) * 4.;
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
    w: u32,
    h: u32,
    logical_w: f32,
    logical_h: f32,
    accent: Hsla,
    energy: f32,
    dark: bool,
    center_mode: f32,
    t: f32,
) -> Arc<RenderImage> {
    let pal = OpticalPalette::from_accent(accent, dark);
    let bgra = rasterize_floor_bgra(w, h, logical_w, logical_h, pal, energy, center_mode, t);
    let buffer = RgbaImage::from_raw(w, h, bgra).expect("valid floor BGRA buffer");
    Arc::new(RenderImage::new([Frame::new(buffer)]))
}

/// Per-column precomputed wave signals (saves 100x redundant noise calls).
#[derive(Clone, Copy, Default)]
struct ColumnWave {
    cu: f32,
    jut: f32,
    gust: f32,
    turb: f32,
    uv_x: f32,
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
    center_mode: f32,
    t: f32,
) -> Vec<u8> {
    let wu = w as usize;
    let hu = h as usize;
    let inv_w = 1. / w as f32;
    let inv_h = 1. / h as f32;
    let energy = energy.clamp(0., 1.);
    let center_mode = center_mode.clamp(0., 1.);
    let dark = pal.dark;

    // Organic breathing curves:
    // - At rest: slow, barely-perceptible ~7s breathing.
    // - Running: deep, living multi-harmonic inhale/exhale (~2.8s + ~4.7s)
    //   that swells both the floor's reach, luminance, and turbulent waves.
    let idle_breath = 0.5 + 0.5 * (t * 0.92).sin();
    let b1 = 0.5 + 0.5 * (t * 2.25).sin();
    let b2 = 0.5 + 0.5 * (t * 1.34 + 1.15).sin();
    let run_breath = (0.68 * b1 + 0.32 * b2).powf(1.20);
    let breath_presence = lerp(0.93 + 0.14 * idle_breath, 0.64 + 0.74 * run_breath, energy);
    let breath_reach = lerp(
        0.02 * (idle_breath - 0.5),
        0.18 * (run_breath - 0.30),
        energy,
    );
    let breath_wave = lerp(1.0, 0.72 + 0.56 * run_breath, energy);

    // 1. Precompute per-column organic wave silhouette & random running swells.
    //    At rest: calm, gentle, shallow drift.
    //    Running: strong, irregular FBM turbulence + wandering energy gusts.
    let cw = wu.div_ceil(CLOUD_STEP) + 2;
    let ch = hu.div_ceil(CLOUD_STEP) + 2;
    let mut cols = vec![ColumnWave::default(); wu];
    let calm_t = t * 0.40;
    let run_t = t * 1.25;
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

        let (cu, jut, gust, turb) = if energy > 0.001 {
            // Irregular multi-scale noise swells drifting in opposing directions.
            let n_big = fbm3(uv_x * 3.5 + run_t * 0.48, run_t * 0.40) - 0.5;
            let n_mid = fbm3(uv_x * 7.4 - run_t * 0.70, run_t * 0.54 + 4.3) - 0.5;
            let n_gust = fbm3(uv_x * 2.0 - run_t * 0.30, run_t * 0.46 + 11.7);
            let chop = (uv_x * 10.6 - run_t * 1.85).sin() * (uv_x * 6.3 + run_t * 1.38 + 0.8).sin();
            let g_env = (0.38 + 1.12 * smoothstep(0.22, 0.82, n_gust)) * breath_wave;
            let turb_val = (n_big * 1.35 + n_mid * 0.68 + chop * 0.24) * g_env;
            let jut_run = jut_calm * 1.2 + turb_val * 0.92;
            let cu_run = (cu_calm + (0.30 + 0.58 * n_big + 0.26 * chop) * g_env).clamp(0.15, 1.55);
            (
                lerp(cu_calm, cu_run, energy),
                lerp(jut_calm, jut_run, energy),
                lerp(0.25, g_env, energy),
                turb_val * energy,
            )
        } else {
            (cu_calm, jut_calm, 0.25, 0.)
        };

        *slot = ColumnWave {
            cu,
            jut,
            gust,
            turb,
            uv_x,
            dx,
            edge_x,
            x_q,
            gx0,
            fx,
        };
    }

    // 2. Coarse 2D grid for domain-warped volumetric mist & 3D perspective
    //    ground-plane wave caustics. Every sample is low-frequency and
    //    bilinearly interpolated, making dot blotches or aliasing impossible.
    let mut cloud_n = vec![0_f32; cw * ch];
    let mut prism_n = vec![0_f32; cw * ch];
    let mut plane_n = vec![0_f32; cw * ch];
    let aspect = (logical_w / logical_h.max(1.)).clamp(1.6, 8.0);
    let flow_t = t * (0.14 + 0.26 * energy);
    let plane_t = t * (0.22 + 0.62 * energy);
    for gy in 0..ch {
        let uv_y = (1. - (gy * CLOUD_STEP) as f32 * inv_h).clamp(0., 1.);
        let py = (uv_y - 0.5) * 1.4;
        // True perspective ground projection: compresses logarithmically into depth
        // toward the center-top vanishing point.
        let depth = 0.38 + uv_y * 1.95;
        let wz = 1.65 * depth.ln();
        for gx in 0..cw {
            let uv_x = ((gx * CLOUD_STEP) as f32 * inv_w).clamp(0., 1.);
            let px = (uv_x - 0.5) * aspect * 0.55;
            let wx = (uv_x - 0.5) * aspect * 0.42 * depth;

            let warp_x = fbm3(px * 1.65 + flow_t, py * 1.65) - 0.5;
            let warp_y = fbm3(px * 1.65 + 3.1, py * 1.65 - flow_t * 0.85) - 0.5;
            let qx = px + 0.24 * warp_x;
            let qy = py + 0.24 * warp_y;

            let idx = gy * cw + gx;
            cloud_n[idx] = fbm3(qx * 2.5 + flow_t, qy * 2.5 + flow_t * 0.65);
            prism_n[idx] = fbm3(qx * 1.7 + flow_t * 0.4, qy * 1.7 - flow_t * 0.55);
            // Smooth 3D ground-plane luminous swell field in perspective space.
            plane_n[idx] = fbm3(wx * 0.95 + plane_t * 0.35, wz * 1.25 - plane_t * 0.55);
        }
    }

    // 3. Per-pixel optical horizon synthesis (BGRA8 straight alpha).
    let mut out = vec![0_u8; wu * hu * 4];
    let floor_weight = 1. - center_mode;
    let reach = (0.42 + 0.24 * energy + breath_reach).max(0.24);
    let inv_reach = 1. / reach;
    let stretch = 0.44 + 0.52 * energy;
    let presence_base = if dark {
        0.44 + 0.50 * energy
    } else {
        0.34 + 0.36 * energy
    };
    let presence =
        presence_base * breath_presence * lerp(1.0, if dark { 1.10 } else { 1.32 }, center_mode);
    let e_prism = if dark {
        0.34 + 0.52 * energy
    } else {
        0.32 + 0.44 * energy
    };
    let breath_bloom = 1. + 0.34 * (run_breath - 0.35) * energy;
    let wave_freq_z = 3.6;
    let wave_scroll = t * (0.55 + 1.85 * energy);
    let dp_ox = (t * 1.7).fract() * 37.;
    let dp_oy = (t * 1.7).fract() * 19.;

    for py in 0..hu {
        // Keep a 2-texel transparent margin at the top (and bottom when
        // floating in centered mode) so bilinear sampling inside the sub-tile
        // never produces a hairline at the boundary.
        if py < 2 || (center_mode > 0.02 && py + 2 >= hu) {
            continue;
        }
        let uv_y = 1. - (py as f32 + 0.5) * inv_h;
        let y = uv_y * inv_reach;
        let floor_top_cap = 1. - smoothstep(0.58, 0.98, uv_y);
        let y_cut = y - 0.24 * stretch;
        let floor_feather = (1. - smoothstep(0.92, 1.54, y_cut)) * floor_top_cap;
        let ey = (uv_y - 0.48) / 0.46;
        let ey2 = ey * ey;
        let has_floor = floor_weight > 0.001 && floor_feather > 0.0005;
        let has_ellipse = center_mode > 0.001 && ey2 < 1.0;
        if !has_floor && !has_ellipse {
            continue;
        }

        let half_span = 0.50 - 0.11 * uv_y.powf(0.90);
        let floor_sheen =
            (-uv_y * 4.6).exp() * 0.18 * (0.40 + 0.60 * energy) * (1. - smoothstep(0.55, 1.25, y));
        let depth = 0.38 + uv_y * 1.95;
        let wz = 1.65 * depth.ln();
        let dof_band =
            smoothstep(0.0, 0.12, uv_y) * (1. - smoothstep(0.32, 0.80, uv_y)) * floor_weight;

        // Coarse bilinear row indices.
        let gy_f = py as f32 / CLOUD_STEP as f32;
        let gy0 = (gy_f as usize).min(ch - 2);
        let fy = gy_f - gy0 as f32;
        let crow0 = gy0 * cw;
        let crow1 = (gy0 + 1) * cw;

        let row_off = py * wu * 4;
        for (px, &col) in cols.iter().enumerate().take(wu.saturating_sub(2)).skip(2) {
            let floor_contrib = if has_floor {
                let x_env = (1. - smoothstep(half_span * 0.56, half_span, col.dx)) * col.edge_x;
                if x_env > 0.0005 {
                    let h_val = (y + stretch * col.jut).max(0.);
                    ((0.74 * (-h_val * h_val * (2.65 + 0.65 * energy)).exp()
                        + 0.26 * (-h_val * 2.15).exp())
                        * (0.74 + 0.42 * col.cu)
                        + floor_sheen)
                        * x_env
                } else {
                    0.0
                }
            } else {
                0.0
            };

            // True smooth convex oval halo when centered in the landing state
            // (peak behind hero + composer, zero concave dark dips, dissolving
            // smoothly to 0 before all four edges).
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

            let glow = floor_contrib * floor_weight + ellipse_contrib * center_mode;
            let outer_feather = floor_feather * floor_weight + center_mode;
            if glow * outer_feather < 0.001 {
                continue;
            }

            // Bilinear lookup of smooth domain-warped mist & perspective wave field.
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

            // Broad, ultra-smooth 3D perspective wave caustics receding into
            // depth (low-frequency continuous sheen, zero dots or sharp edges).
            let (p_swell, depth_caustic) = if dof_band > 0.001 {
                let p_swell = bilerp(
                    plane_n[crow0 + col.gx0],
                    plane_n[crow0 + col.gx0 + 1],
                    plane_n[crow1 + col.gx0],
                    plane_n[crow1 + col.gx0 + 1],
                    col.fx,
                    fy,
                );
                let wx = (col.uv_x - 0.5) * aspect * 0.42 * depth;
                let wave_phase = wz * wave_freq_z - wave_scroll
                    + 1.35 * (wx * 0.85 + 0.25 * t).sin()
                    + (2.4 + 2.6 * energy) * (p_swell - 0.5)
                    + col.turb * 1.4;
                let s = 0.5 + 0.5 * wave_phase.sin();
                let soft_crest = s * s * (0.82 + 0.18 * s);
                let depth_caustic = soft_crest
                    * smoothstep(0.28, 0.78, p_swell)
                    * dof_band
                    * (0.28 + 0.72 * energy);
                (p_swell, depth_caustic)
            } else {
                (0.5, 0.0)
            };

            // Modulate optical mist density gently: smooth & even inside the
            // centered ellipse, richer cloud turbulence on the bottom floor.
            let mist_mod = lerp(
                0.74 + 0.44 * n + 0.22 * depth_caustic,
                0.90 + 0.18 * n,
                center_mode,
            );
            let fd_raw = (1. - (-1.85 * glow * mist_mod).exp()) * 1.13;
            let hot = 0.68 * smoothstep(0.60, 1.0, fd_raw);
            let fd = fd_raw * outer_feather;
            if fd <= 0.001 {
                continue;
            }

            // Optical base + prismatic dispersion colors (Obsidian Prism recipe).
            let base_phase = col.x_q * 0.80 + t * 0.09 + 0.18 * pn;
            let prism_phase = col.x_q * 0.90 - t * (0.09 + 0.08 * energy)
                + 0.30 * pn
                + 0.24 * y * floor_weight
                + 0.14 * col.jut * floor_weight
                + 0.12 * p_swell;
            let base_col = pal.eval_base(base_phase);
            let prism_col = pal.eval_prism(prism_phase);

            let (mut rgb, out_alpha) = if dark {
                let blended = lmix(base_col, prism_col, smoothstep01(e_prism));
                let boost = (1.12
                    + 0.26 * smoothstep(-0.22, 0.26, -col.jut) * col.gust * floor_weight
                    + 0.28 * hot * (0.45 + 0.55 * energy)
                    + 0.36 * depth_caustic)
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
                // Subtle opalescent sheen along broad 3D perspective crests.
                let rgb = lmix(
                    base_rgb,
                    pal.sheen,
                    (depth_caustic * (0.28 + 0.14 * run_breath * energy)).clamp(0., 0.38),
                );
                let a = (fd * 0.66 * presence).clamp(0., 0.84);
                (rgb, a)
            } else {
                // Silky frosted-crystal light mode: pure airy tint with soft
                // pearlescent wave-crest lift (no dark spots or dirty speckles).
                let mix_w = ((0.40 + 0.44 * e_prism)
                    * (0.58 + 0.42 * smoothstep(-0.24, 0.28, -col.jut)))
                .clamp(0., 0.88);
                let ink = mix3(base_col, prism_col, mix_w);
                let sheen_w = (depth_caustic * 0.34 + hot * 0.16).clamp(0., 0.42);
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
    let mut px = (x * 123.34).fract();
    let mut py = (y * 456.21).fract();
    if px < 0. {
        px += 1.;
    }
    if py < 0. {
        py += 1.;
    }
    let d = px * (px + 45.32) + py * (py + 45.32);
    px += d;
    py += d;
    let v = (px * py).fract();
    if v < 0. { v + 1. } else { v }
}

/// Interleaved Gradient Noise (for silky 8-bit anti-banding dithering).
#[inline]
fn ign(x: f32, y: f32) -> f32 {
    let inner = (x * 0.067_110_56 + y * 0.005_837_15).rem_euclid(1.);
    (52.982_918 * inner).rem_euclid(1.)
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
        let bgra = rasterize_floor_bgra(w, h, 1000., 200., pal, 1.0, 0.0, 3.7);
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
        let bgra = rasterize_floor_bgra(w, h, 1000., 360., pal, 0.0, 1.0, 2.5);
        let alpha = |x: u32, y: u32| bgra[((y * w + x) * 4 + 3) as usize];

        for x in 0..w {
            assert_eq!(alpha(x, 0), 0, "centered top must be transparent at x={x}");
            assert_eq!(
                alpha(x, h - 1),
                0,
                "centered bottom must be transparent at x={x}"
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
    fn running_state_has_stronger_presence_and_variation_than_idle() {
        let pal = OpticalPalette::from_accent(rgb(0xffad82).into(), true);
        let (w, h) = (240_u32, 80_u32);
        let idle = rasterize_floor_bgra(w, h, 1000., 200., pal, 0.0, 0.0, 4.2);
        let run_a = rasterize_floor_bgra(w, h, 1000., 200., pal, 1.0, 0.0, 4.2);
        let run_b = rasterize_floor_bgra(w, h, 1000., 200., pal, 1.0, 0.0, 5.4);
        let idle_b = rasterize_floor_bgra(w, h, 1000., 200., pal, 0.0, 0.0, 5.4);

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
        let sample_range = |energy: f32| {
            let mut min_a = f32::MAX;
            let mut max_a = 0_f32;
            for step in 0..16 {
                let t = step as f32 * 0.25;
                let buf = rasterize_floor_bgra(w, h, 1000., 210., pal, energy, 0.0, t);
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
        let (idle_min, idle_max) = sample_range(0.0);
        let (run_min, run_max) = sample_range(1.0);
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
        let p_a = RenderedParams::new(0.0, 0.0, 4.00);
        let p_b = RenderedParams::new(0.0, 0.0, 4.08);
        assert_eq!(p_a, p_b);
        assert_ne!(p_a, RenderedParams::new(0.0, 0.0, 5.0));
    }
}
