use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use uuid::Uuid;

pub const AVATAR_GRID_SIZE: u8 = 11;

/// 24-bit RGB color (`0xRRGGBB`), serialized compactly as `"#rrggbb"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RgbColor(pub u32);

impl RgbColor {
    pub const fn new(rgb: u32) -> Self {
        Self(rgb & 0x00FF_FFFF)
    }

    pub const fn rgb(self) -> (u8, u8, u8) {
        (
            ((self.0 >> 16) & 0xFF) as u8,
            ((self.0 >> 8) & 0xFF) as u8,
            (self.0 & 0xFF) as u8,
        )
    }

    /// Perceptual brightness check for choosing dark vs light foreground contrast icons.
    pub const fn is_light(self) -> bool {
        let (r, g, b) = self.rgb();
        (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) >= 155_000
    }

    pub fn to_hex_string(self) -> String {
        format!("#{:06x}", self.0 & 0x00FF_FFFF)
    }

    pub fn parse_hex(input: &str) -> Option<Self> {
        let s = input.trim().strip_prefix('#').unwrap_or(input.trim());
        match s.len() {
            6 if s.bytes().all(|b| b.is_ascii_hexdigit()) => {
                u32::from_str_radix(s, 16).ok().map(Self::new)
            }
            3 if s.bytes().all(|b| b.is_ascii_hexdigit()) => {
                let mut rgb = 0u32;
                for ch in s.chars() {
                    let d = ch.to_digit(16)?;
                    rgb = (rgb << 8) | (d << 4) | d;
                }
                Some(Self::new(rgb))
            }
            _ => None,
        }
    }
}

impl fmt::Display for RgbColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:06x}", self.0 & 0x00FF_FFFF)
    }
}

impl Serialize for RgbColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex_string())
    }
}

impl<'de> Deserialize<'de> for RgbColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse_hex(&raw).ok_or_else(|| de::Error::custom(format!("invalid hex color: {raw}")))
    }
}

/// Fixed anatomical zones inside the 11×11 full-bleed face grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotAvatarZone {
    LeftEye = 0,
    RightEye = 1,
    Nose = 2,
    Mouth = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneSpec {
    pub x: u8,
    pub y: u8,
    pub w: u8,
    pub h: u8,
    pub min_px: u8,
    pub max_px: u8,
}

impl ZoneSpec {
    pub const fn bit_mask_limit(self) -> u16 {
        let bits = (self.w as u32) * (self.h as u32);
        ((1u32 << bits) - 1) as u16
    }
}

impl BotAvatarZone {
    pub const ALL: [Self; 4] = [Self::LeftEye, Self::RightEye, Self::Nose, Self::Mouth];

    pub const fn spec(self) -> ZoneSpec {
        match self {
            // 2-row forehead prevents rounded-corner clipping at 16px-30px UI sizes
            Self::LeftEye => ZoneSpec {
                x: 1,
                y: 2,
                w: 3,
                h: 3,
                min_px: 2,
                max_px: 5,
            },
            Self::RightEye => ZoneSpec {
                x: 7,
                y: 2,
                w: 3,
                h: 3,
                min_px: 2,
                max_px: 5,
            },
            Self::Nose => ZoneSpec {
                x: 4,
                y: 6,
                w: 3,
                h: 1,
                min_px: 1,
                max_px: 3,
            },
            Self::Mouth => ZoneSpec {
                x: 3,
                y: 8,
                w: 5,
                h: 2,
                min_px: 3,
                max_px: 7,
            },
        }
    }

    pub fn locate(gx: u8, gy: u8) -> Option<(Self, u8, u8)> {
        for zone in Self::ALL {
            let s = zone.spec();
            if gx >= s.x && gx < s.x + s.w && gy >= s.y && gy < s.y + s.h {
                return Some((zone, gx - s.x, gy - s.y));
            }
        }
        None
    }
}

/// Editable color slots: face base + 4 anatomical feature zones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotAvatarColorSlot {
    Background = 0,
    LeftEye = 1,
    RightEye = 2,
    Nose = 3,
    Mouth = 4,
}

impl BotAvatarColorSlot {
    pub const ALL: [Self; 5] = [
        Self::Background,
        Self::LeftEye,
        Self::RightEye,
        Self::Nose,
        Self::Mouth,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EyePairMode {
    Mirror,
    SameDirection,
}

/// Curated Pop-Block face background swatches for quick customization.
pub const FACE_BG_SWATCHES: [RgbColor; 12] = [
    RgbColor::new(0xFFD84D), // Sunny Lego Yellow
    RgbColor::new(0x7EE2C8), // BMO Mint
    RgbColor::new(0xFF9EB5), // Bubblegum Coral
    RgbColor::new(0x8CC8FF), // Sky Blue
    RgbColor::new(0xC6B8FF), // Taro Lilac
    RgbColor::new(0xFFB36B), // Tangerine Pop
    RgbColor::new(0xB8EB8A), // Matcha Lime
    RgbColor::new(0xF5F1E6), // Cream Vinyl White
    RgbColor::new(0xFF9685), // Peach Pop
    RgbColor::new(0x9BE7D8), // Seafoam Block
    RgbColor::new(0xD6CBFF), // Soft Lavender
    RgbColor::new(0xEEF1FC), // Ice Block White
];

/// Curated Pop-Block feature ink & accent swatches.
pub const FEATURE_COLOR_SWATCHES: [RgbColor; 12] = [
    RgbColor::new(0x18213B), // Deep Navy Ink
    RgbColor::new(0x24152B), // Espresso Plum Ink
    RgbColor::new(0x122B29), // Deep Forest Ink
    RgbColor::new(0xC93054), // Berry Brick Red
    RgbColor::new(0xE05324), // Toy Tangerine Accent
    RgbColor::new(0x2454B5), // Cobalt Block Blue
    RgbColor::new(0x5A43B5), // Grape Accent
    RgbColor::new(0x0B6E54), // Emerald Accent
    RgbColor::new(0x8F2436), // Crimson Ink
    RgbColor::new(0xFFFFFF), // Pure Crisp White
    RgbColor::new(0xFFE066), // Bright Lemon Pop
    RgbColor::new(0x72DDBE), // Mint Highlight
];

struct PopBlockPalette {
    bg: u32,
    eye: u32,
    nose: u32,
    mouth: u32,
}

const POP_BLOCK_PALETTES: [PopBlockPalette; 18] = [
    PopBlockPalette {
        bg: 0xFFD84D,
        eye: 0x18213B,
        nose: 0xE05324,
        mouth: 0xC93054,
    },
    PopBlockPalette {
        bg: 0xFFE169,
        eye: 0x231836,
        nose: 0x231836,
        mouth: 0xD43B5E,
    },
    PopBlockPalette {
        bg: 0x7EE2C8,
        eye: 0x122B29,
        nose: 0x0B6E54,
        mouth: 0xC93458,
    },
    PopBlockPalette {
        bg: 0x9BE7D8,
        eye: 0x16243B,
        nose: 0xE05A2B,
        mouth: 0x16243B,
    },
    PopBlockPalette {
        bg: 0xFF9EB5,
        eye: 0x261423,
        nose: 0xB52D53,
        mouth: 0x261423,
    },
    PopBlockPalette {
        bg: 0xFFB5C5,
        eye: 0x1E1B38,
        nose: 0xE04F33,
        mouth: 0xB82E52,
    },
    PopBlockPalette {
        bg: 0x8CC8FF,
        eye: 0x152442,
        nose: 0x2454B5,
        mouth: 0xD1365A,
    },
    PopBlockPalette {
        bg: 0xA6D8FF,
        eye: 0x18213B,
        nose: 0xE05324,
        mouth: 0x18213B,
    },
    PopBlockPalette {
        bg: 0xC6B8FF,
        eye: 0x1D163B,
        nose: 0x5A43B5,
        mouth: 0xC93054,
    },
    PopBlockPalette {
        bg: 0xD6CBFF,
        eye: 0x211940,
        nose: 0x211940,
        mouth: 0xD13B63,
    },
    PopBlockPalette {
        bg: 0xFFB36B,
        eye: 0x261710,
        nose: 0xB8371A,
        mouth: 0x261710,
    },
    PopBlockPalette {
        bg: 0xFFC685,
        eye: 0x1B2138,
        nose: 0xD94826,
        mouth: 0xB52B4E,
    },
    PopBlockPalette {
        bg: 0xB8EB8A,
        eye: 0x172B1A,
        nose: 0x267339,
        mouth: 0xC93856,
    },
    PopBlockPalette {
        bg: 0xCDF2A7,
        eye: 0x182436,
        nose: 0xE05324,
        mouth: 0x182436,
    },
    PopBlockPalette {
        bg: 0xF5F1E6,
        eye: 0x18213B,
        nose: 0xE05324,
        mouth: 0xD1365A,
    },
    PopBlockPalette {
        bg: 0xEEF1FC,
        eye: 0x1F2647,
        nose: 0x5A43B5,
        mouth: 0xD1365A,
    },
    PopBlockPalette {
        bg: 0xFF9685,
        eye: 0x261519,
        nose: 0x8F2436,
        mouth: 0x261519,
    },
    PopBlockPalette {
        bg: 0xFFD2B8,
        eye: 0x211A30,
        nose: 0xD94E28,
        mouth: 0xBF3054,
    },
];

/// Compact 11×11 full-face Pop-Block pixel avatar (28 bytes in memory, `Copy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BotAvatar {
    /// Bitmasks for `[left_eye (3×3), right_eye (3×3), nose (3×1), mouth (5×2)]`.
    pub masks: [u16; 4],
    /// Colors for `[bg, left_eye, right_eye, nose, mouth]`.
    pub colors: [RgbColor; 5],
}

impl Default for BotAvatar {
    fn default() -> Self {
        Self::from_seed(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C834)
    }
}

impl BotAvatar {
    pub fn random() -> Self {
        Self::from_seed(Uuid::new_v4().as_u128())
    }

    pub fn from_uuid(id: Uuid) -> Self {
        Self::from_seed(id.as_u128())
    }

    pub fn from_seed(seed: u128) -> Self {
        let mut rng = SplitMix64::from_u128(seed);
        let colors = sample_pop_palette(&mut rng, true);
        let (left_eye, right_eye) = generate_paired_eyes(&mut rng);
        let nose = generate_nose_mask(&mut rng);
        let mouth = generate_mouth_mask(&mut rng);
        Self {
            masks: [left_eye, right_eye, nose, mouth],
            colors,
        }
    }

    pub fn sanitized(mut self) -> Self {
        for zone in BotAvatarZone::ALL {
            self.masks[zone as usize] &= zone.spec().bit_mask_limit();
        }
        self
    }

    pub fn bg(self) -> RgbColor {
        self.colors[BotAvatarColorSlot::Background as usize]
    }

    pub fn color(self, slot: BotAvatarColorSlot) -> RgbColor {
        self.colors[slot as usize]
    }

    pub fn set_color(&mut self, slot: BotAvatarColorSlot, color: RgbColor, link_eyes: bool) {
        self.colors[slot as usize] = color;
        if link_eyes
            && matches!(
                slot,
                BotAvatarColorSlot::LeftEye | BotAvatarColorSlot::RightEye
            )
        {
            self.colors[BotAvatarColorSlot::LeftEye as usize] = color;
            self.colors[BotAvatarColorSlot::RightEye as usize] = color;
        }
    }

    pub fn zone_color(self, zone: BotAvatarZone) -> RgbColor {
        self.colors[(zone as usize) + 1]
    }

    pub fn zone_mask(self, zone: BotAvatarZone) -> u16 {
        self.masks[zone as usize] & zone.spec().bit_mask_limit()
    }

    pub fn inferred_eye_pair_mode(self) -> EyePairMode {
        let left = self.zone_mask(BotAvatarZone::LeftEye);
        let right = self.zone_mask(BotAvatarZone::RightEye);
        let spec = BotAvatarZone::LeftEye.spec();
        let mirrored = mirror_mask_horiz(left, spec.w, spec.h);
        if right == left && right != mirrored {
            EyePairMode::SameDirection
        } else {
            EyePairMode::Mirror
        }
    }

    pub fn reroll_all(&mut self, link_eyes_color: bool) {
        let mut rng = SplitMix64::from_u128(Uuid::new_v4().as_u128());
        self.colors = sample_pop_palette(&mut rng, link_eyes_color);
        let (left_eye, right_eye) = generate_paired_eyes(&mut rng);
        self.masks = [
            left_eye,
            right_eye,
            generate_nose_mask(&mut rng),
            generate_mouth_mask(&mut rng),
        ];
    }

    pub fn reroll_pixels(&mut self) {
        let mut rng = SplitMix64::from_u128(Uuid::new_v4().as_u128());
        let (left_eye, right_eye) = generate_paired_eyes(&mut rng);
        self.masks = [
            left_eye,
            right_eye,
            generate_nose_mask(&mut rng),
            generate_mouth_mask(&mut rng),
        ];
    }

    pub fn reroll_palette(&mut self, link_eyes_color: bool) {
        let mut rng = SplitMix64::from_u128(Uuid::new_v4().as_u128());
        // Avoid picking the exact same background color twice in a row
        for _ in 0..6 {
            let next = sample_pop_palette(&mut rng, link_eyes_color);
            if next[0] != self.colors[0] {
                self.colors = next;
                return;
            }
        }
        self.colors = sample_pop_palette(&mut rng, link_eyes_color);
    }

    pub fn reroll_bg(&mut self) {
        let mut rng = SplitMix64::from_u128(Uuid::new_v4().as_u128());
        let current = self.bg();
        for _ in 0..8 {
            let pick = FACE_BG_SWATCHES[rng.gen_usize(FACE_BG_SWATCHES.len())];
            if pick != current {
                self.colors[BotAvatarColorSlot::Background as usize] = pick;
                return;
            }
        }
    }

    pub fn clear_nose(&mut self) {
        self.masks[BotAvatarZone::Nose as usize] = 0;
    }

    pub fn toggle_no_nose(&mut self) {
        if self.zone_mask(BotAvatarZone::Nose) == 0 {
            self.masks[BotAvatarZone::Nose as usize] = 0b010;
        } else {
            self.masks[BotAvatarZone::Nose as usize] = 0;
        }
    }

    pub fn cycle_visible_nose(&mut self) {
        let next = match self.zone_mask(BotAvatarZone::Nose) {
            0b010 => 0b111,
            _ => 0b010,
        };
        self.masks[BotAvatarZone::Nose as usize] = next;
    }

    pub fn reroll_eyes(&mut self) {
        let mut rng = SplitMix64::from_u128(Uuid::new_v4().as_u128());
        for _ in 0..6 {
            let (l, r) = generate_paired_eyes(&mut rng);
            if l != self.masks[0] || r != self.masks[1] {
                self.masks[0] = l;
                self.masks[1] = r;
                return;
            }
        }
    }

    pub fn reroll_nose(&mut self) {
        // Nose has 3 valid symmetric states: 0 (no nose), 0b010 (`•`), 0b111 (`───`).
        // Cycling/picking a distinct state gives instant visual feedback on manual click.
        let mut rng = SplitMix64::from_u128(Uuid::new_v4().as_u128());
        let choices = [0u16, 0b010, 0b111];
        let current = self.zone_mask(BotAvatarZone::Nose);
        let others: Vec<u16> = choices.into_iter().filter(|&m| m != current).collect();
        self.masks[BotAvatarZone::Nose as usize] = others[rng.gen_usize(others.len())];
    }

    pub fn reroll_mouth(&mut self) {
        let mut rng = SplitMix64::from_u128(Uuid::new_v4().as_u128());
        for _ in 0..6 {
            let m = generate_mouth_mask(&mut rng);
            if m != self.masks[BotAvatarZone::Mouth as usize] {
                self.masks[BotAvatarZone::Mouth as usize] = m;
                return;
            }
        }
    }

    pub fn set_eye_pair_mode(&mut self, mode: EyePairMode) {
        let spec = BotAvatarZone::LeftEye.spec();
        let left = self.zone_mask(BotAvatarZone::LeftEye);
        self.masks[BotAvatarZone::RightEye as usize] = match mode {
            EyePairMode::Mirror => mirror_mask_horiz(left, spec.w, spec.h),
            EyePairMode::SameDirection => left,
        };
    }

    /// Toggle a cell `(gx, gy)` inside one of the 4 zones while preserving horizontal symmetry / eye pairing.
    pub fn toggle_grid_cell(&mut self, gx: u8, gy: u8, eye_mode: EyePairMode) -> bool {
        let Some((zone, lx, ly)) = BotAvatarZone::locate(gx, gy) else {
            return false;
        };
        let spec = zone.spec();
        let bit = 1u16 << (ly * spec.w + lx);
        let next_on = (self.masks[zone as usize] & bit) == 0;
        let apply = |mask: &mut u16, x: u8, y: u8| {
            let b = 1u16 << (y * spec.w + x);
            if next_on {
                *mask |= b;
            } else {
                *mask &= !b;
            }
        };

        match zone {
            BotAvatarZone::Mouth | BotAvatarZone::Nose => {
                apply(&mut self.masks[zone as usize], lx, ly);
                apply(&mut self.masks[zone as usize], spec.w - 1 - lx, ly);
            }
            BotAvatarZone::LeftEye | BotAvatarZone::RightEye => {
                apply(&mut self.masks[zone as usize], lx, ly);
                let other = if zone == BotAvatarZone::LeftEye {
                    BotAvatarZone::RightEye
                } else {
                    BotAvatarZone::LeftEye
                };
                let paired_x = match eye_mode {
                    EyePairMode::Mirror => spec.w - 1 - lx,
                    EyePairMode::SameDirection => lx,
                };
                apply(&mut self.masks[other as usize], paired_x, ly);
            }
        }
        true
    }

    /// Merged horizontal pixel runs `(grid_x, grid_y, run_width, color)` for seam-free quad painting.
    pub fn horizontal_runs(self) -> Vec<(u8, u8, u8, RgbColor)> {
        let mut runs = Vec::with_capacity(16);
        for zone in BotAvatarZone::ALL {
            let mask = self.zone_mask(zone);
            if mask == 0 {
                continue;
            }
            let spec = zone.spec();
            let color = self.zone_color(zone);
            for ly in 0..spec.h {
                let mut lx = 0;
                while lx < spec.w {
                    let bit = (mask >> (ly * spec.w + lx)) & 1;
                    if bit == 0 {
                        lx += 1;
                        continue;
                    }
                    let mut run = 1;
                    while lx + run < spec.w && ((mask >> (ly * spec.w + lx + run)) & 1) == 1 {
                        run += 1;
                    }
                    runs.push((spec.x + lx, spec.y + ly, run, color));
                    lx += run;
                }
            }
        }
        runs
    }
}

// ---------- Deterministic SplitMix64 PRNG & 4-Connected Single-Stroke Rules ----------

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn from_u128(seed: u128) -> Self {
        let folded = (seed as u64) ^ ((seed >> 64) as u64).rotate_left(17) ^ 0x9E37_79B9_7F4A_7C15;
        let mut s = Self {
            state: if folded == 0 {
                0xBF58_476D_1CE4_E5B9
            } else {
                folded
            },
        };
        let _ = s.next_u64();
        s
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_usize(&mut self, upper: usize) -> usize {
        debug_assert!(upper > 0);
        ((self.next_u64() as u128 * upper as u128) >> 64) as usize
    }

    fn gen_range_u8(&mut self, min_inclusive: u8, max_inclusive: u8) -> u8 {
        let span = (max_inclusive - min_inclusive) as usize + 1;
        min_inclusive + self.gen_usize(span) as u8
    }

    /// Probability check in basis points (`0..=100`, true with probability `pct / 100`).
    fn chance_pct(&mut self, pct: u8) -> bool {
        (self.gen_usize(100) as u8) < pct
    }
}

fn sample_pop_palette(rng: &mut SplitMix64, link_eyes: bool) -> [RgbColor; 5] {
    let pick = &POP_BLOCK_PALETTES[rng.gen_usize(POP_BLOCK_PALETTES.len())];
    let right_eye = if !link_eyes && rng.chance_pct(50) {
        pick.mouth
    } else {
        pick.eye
    };
    [
        RgbColor::new(pick.bg),
        RgbColor::new(pick.eye),
        RgbColor::new(right_eye),
        RgbColor::new(pick.nose),
        RgbColor::new(pick.mouth),
    ]
}

pub fn mirror_mask_horiz(mask: u16, w: u8, h: u8) -> u16 {
    let mut out = 0u16;
    for y in 0..h {
        for x in 0..w {
            if ((mask >> (y * w + x)) & 1) == 1 {
                let mx = w - 1 - x;
                out |= 1u16 << (y * w + mx);
            }
        }
    }
    out
}

fn would_create_2x2(grid: &[[bool; 8]; 8], w: u8, h: u8, x: u8, y: u8, symmetric: bool) -> bool {
    let mx = if symmetric { w - 1 - x } else { x };
    let is_on = |cx: i8, cy: i8| -> bool {
        if cx < 0 || cy < 0 || cx >= w as i8 || cy >= h as i8 {
            return false;
        }
        let (ux, uy) = (cx as u8, cy as u8);
        if uy == y && (ux == x || ux == mx) {
            return true;
        }
        grid[uy as usize][ux as usize]
    };
    let check_at = |px: u8, py: u8| -> bool {
        for dy in -1i8..=0 {
            for dx in -1i8..=0 {
                let x0 = px as i8 + dx;
                let y0 = py as i8 + dy;
                if x0 >= 0
                    && y0 >= 0
                    && x0 + 1 < w as i8
                    && y0 + 1 < h as i8
                    && is_on(x0, y0)
                    && is_on(x0 + 1, y0)
                    && is_on(x0, y0 + 1)
                    && is_on(x0 + 1, y0 + 1)
                {
                    return true;
                }
            }
        }
        false
    };
    check_at(x, y) || (mx != x && check_at(mx, y))
}

fn count_ortho_neighbors(grid: &[[bool; 8]; 8], w: u8, h: u8, x: u8, y: u8) -> u8 {
    let mut n = 0;
    if x > 0 && grid[y as usize][(x - 1) as usize] {
        n += 1;
    }
    if x + 1 < w && grid[y as usize][(x + 1) as usize] {
        n += 1;
    }
    if y > 0 && grid[(y - 1) as usize][x as usize] {
        n += 1;
    }
    if y + 1 < h && grid[(y + 1) as usize][x as usize] {
        n += 1;
    }
    n
}

/// Grows a single 4-connected 1px-wide orthogonal stroke (`连通笔画`), optionally symmetric horizontally.
fn grow_connected_stroke_mask(
    rng: &mut SplitMix64,
    w: u8,
    h: u8,
    target_count: u8,
    symmetric: bool,
) -> u16 {
    if target_count == 0 || w == 0 || h == 0 {
        return 0;
    }
    debug_assert!(w <= 8 && h <= 8);
    let mut grid = [[false; 8]; 8];
    let mut active = 0u8;

    let set_cell = |x: u8, y: u8, g: &mut [[bool; 8]; 8], active: &mut u8| {
        if !g[y as usize][x as usize] {
            g[y as usize][x as usize] = true;
            *active += 1;
        }
        if symmetric {
            let mx = w - 1 - x;
            if !g[y as usize][mx as usize] {
                g[y as usize][mx as usize] = true;
                *active += 1;
            }
        }
    };

    if symmetric {
        let center = w / 2;
        let sy = rng.gen_usize(h as usize) as u8;
        set_cell(center, sy, &mut grid, &mut active);

        let half_w = w.div_ceil(2);
        let mut weighted = Vec::with_capacity(32);
        for _ in 0..32 {
            if active >= target_count {
                break;
            }
            weighted.clear();
            for y in 0..h {
                for x in 0..half_w {
                    if grid[y as usize][x as usize] {
                        continue;
                    }
                    let nb = count_ortho_neighbors(&grid, w, h, x, y);
                    if nb == 0 || would_create_2x2(&grid, w, h, x, y, true) {
                        continue;
                    }
                    let weight = if nb == 1 { 5 } else { 1 };
                    for _ in 0..weight {
                        weighted.push((x, y));
                    }
                }
            }
            if weighted.is_empty() {
                break;
            }
            let (nx, ny) = weighted[rng.gen_usize(weighted.len())];
            set_cell(nx, ny, &mut grid, &mut active);
        }
    } else {
        let sx = if rng.chance_pct(65) {
            w / 2
        } else {
            rng.gen_usize(w as usize) as u8
        };
        let sy = if rng.chance_pct(65) {
            h / 2
        } else {
            rng.gen_usize(h as usize) as u8
        };
        set_cell(sx, sy, &mut grid, &mut active);

        let mut weighted = Vec::with_capacity(32);
        for _ in 0..32 {
            if active >= target_count {
                break;
            }
            weighted.clear();
            for y in 0..h {
                for x in 0..w {
                    if grid[y as usize][x as usize] {
                        continue;
                    }
                    let nb = count_ortho_neighbors(&grid, w, h, x, y);
                    if nb == 0 || would_create_2x2(&grid, w, h, x, y, false) {
                        continue;
                    }
                    let weight = if nb == 1 { 5 } else { 1 };
                    for _ in 0..weight {
                        weighted.push((x, y));
                    }
                }
            }
            if weighted.is_empty() {
                break;
            }
            let (nx, ny) = weighted[rng.gen_usize(weighted.len())];
            set_cell(nx, ny, &mut grid, &mut active);
        }
    }

    let mut mask = 0u16;
    for y in 0..h {
        for x in 0..w {
            if grid[y as usize][x as usize] {
                mask |= 1u16 << (y * w + x);
            }
        }
    }
    mask
}

fn generate_single_eye_mask(rng: &mut SplitMix64) -> u16 {
    let spec = BotAvatarZone::LeftEye.spec();
    let target = rng.gen_range_u8(spec.min_px, spec.max_px);
    grow_connected_stroke_mask(rng, spec.w, spec.h, target, false)
}

fn generate_paired_eyes(rng: &mut SplitMix64) -> (u16, u16) {
    let spec = BotAvatarZone::LeftEye.spec();
    // 100% paired: 70% mirror symmetric, 30% parallel same-direction gaze
    let mirror = rng.chance_pct(70);
    let mut left = generate_single_eye_mask(rng);
    if !mirror && left == mirror_mask_horiz(left, spec.w, spec.h) {
        left = generate_single_eye_mask(rng);
    }
    let right = if mirror {
        mirror_mask_horiz(left, spec.w, spec.h)
    } else {
        left
    };
    (left, right)
}

fn generate_nose_mask(rng: &mut SplitMix64) -> u16 {
    // 50% probability of 0-pixel nose; remaining 50% is symmetric connected stroke (`•` or `───`)
    if rng.chance_pct(50) {
        return 0;
    }
    let spec = BotAvatarZone::Nose.spec();
    let target = if rng.chance_pct(62) { 1 } else { 3 };
    grow_connected_stroke_mask(rng, spec.w, spec.h, target, true)
}

fn generate_mouth_mask(rng: &mut SplitMix64) -> u16 {
    let spec = BotAvatarZone::Mouth.spec();
    let target = if rng.chance_pct(10) {
        2
    } else {
        rng.gen_range_u8(spec.min_px, spec.max_px)
    };
    grow_connected_stroke_mask(rng, spec.w, spec.h, target, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn is_single_4_connected_component(mask: u16, w: u8, h: u8) -> bool {
        if mask == 0 {
            return true;
        }
        let mut cells = Vec::new();
        for y in 0..h {
            for x in 0..w {
                if ((mask >> (y * w + x)) & 1) == 1 {
                    cells.push((x, y));
                }
            }
        }
        let mut visited = vec![false; cells.len()];
        let mut q = VecDeque::new();
        visited[0] = true;
        q.push_back(cells[0]);
        let mut seen = 0;
        while let Some((cx, cy)) = q.pop_front() {
            seen += 1;
            for (idx, &(nx, ny)) in cells.iter().enumerate() {
                if !visited[idx] && (cx.abs_diff(nx) as u16 + cy.abs_diff(ny) as u16) == 1 {
                    visited[idx] = true;
                    q.push_back((nx, ny));
                }
            }
        }
        seen == cells.len()
    }

    fn has_2x2_block(mask: u16, w: u8, h: u8) -> bool {
        let on = |x: u8, y: u8| ((mask >> (y * w + x)) & 1) == 1;
        for y in 0..h.saturating_sub(1) {
            for x in 0..w.saturating_sub(1) {
                if on(x, y) && on(x + 1, y) && on(x, y + 1) && on(x + 1, y + 1) {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn procedural_avatars_enforce_symmetry_connected_strokes_and_50pct_no_nose() {
        let mut no_nose_count = 0usize;
        let samples = 400usize;
        for i in 0..samples {
            let av = BotAvatar::from_seed((i as u128).wrapping_mul(0x9E37_79B9_7F4A_7C15) + 17);

            // 1. Eyes must be 100% mirror-symmetric OR parallel same-direction
            let left = av.zone_mask(BotAvatarZone::LeftEye);
            let right = av.zone_mask(BotAvatarZone::RightEye);
            let eye_spec = BotAvatarZone::LeftEye.spec();
            assert!(left != 0 && right != 0);
            assert!(
                right == left || right == mirror_mask_horiz(left, eye_spec.w, eye_spec.h),
                "eyes must be mirrored or same-direction"
            );

            // 2. Nose & mouth must be 100% horizontally symmetric
            let nose = av.zone_mask(BotAvatarZone::Nose);
            let nose_spec = BotAvatarZone::Nose.spec();
            assert_eq!(nose, mirror_mask_horiz(nose, nose_spec.w, nose_spec.h));
            if nose == 0 {
                no_nose_count += 1;
            }

            let mouth = av.zone_mask(BotAvatarZone::Mouth);
            let mouth_spec = BotAvatarZone::Mouth.spec();
            assert!(mouth != 0);
            assert_eq!(mouth, mirror_mask_horiz(mouth, mouth_spec.w, mouth_spec.h));

            // 3. Every zone must be a single 4-connected 1px stroke without 2×2 solid lumps
            for zone in BotAvatarZone::ALL {
                let s = zone.spec();
                let m = av.zone_mask(zone);
                assert!(
                    is_single_4_connected_component(m, s.w, s.h),
                    "zone {zone:?} mask {m:#b} is not 4-connected"
                );
                assert!(
                    !has_2x2_block(m, s.w, s.h),
                    "zone {zone:?} mask {m:#b} contains a 2x2 solid block"
                );
            }
        }
        // 50% nose emptiness within statistical margin (400 samples -> expect ~200)
        assert!(
            (150..=250).contains(&no_nose_count),
            "unexpected no-nose frequency: {no_nose_count}/{samples}"
        );
    }

    #[test]
    fn json_roundtrip_is_compact_and_hex_formatted() {
        let av = BotAvatar::from_seed(42);
        let json = serde_json::to_string(&av).unwrap();
        assert!(
            json.len() < 120,
            "serialized avatar should stay compact: {json}"
        );
        assert!(json.contains('#'));
        let decoded: BotAvatar = serde_json::from_str(&json).unwrap();
        assert_eq!(av, decoded);
    }
}
