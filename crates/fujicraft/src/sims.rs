//! Sixteen film looks named after the Fujifilm film simulations, each a procedural 17×17×17 3D LUT.
//!
//! Every look is our own construction from a handful of parameters ([`Look`]): a monotonic tone curve on
//! OkLab lightness (midtone lift, an S-curve about a pivot, black and white levels), a global chroma scale,
//! hue bands that scale chroma, rotate hue and shift lightness of one family of colours, and tints added to
//! the shadows and highlights; or, for the monochrome looks, a weighted mix of the linear channels (the
//! colour filter) through the same tone curve. Nothing is measured from a camera or copied from anyone's
//! LUT: the looks describe each simulation's published character in our own numbers.
//!
//! The LUTs map display-encoded sRGB to display-encoded sRGB (as the pipeline applies `lut:` profiles),
//! are clamped to `[0, 1]`, are deterministic and are generated once per process.

use std::sync::OnceLock;

use lightcraft_color::perceptual::{lab_to_lch, lch_to_lab, oklab_from_2020, oklab_to_2020};
use lightcraft_color::transfer::{linear_to_srgb, srgb_to_linear};
use lightcraft_color::{Mat3, REC2020, SRGB};
use lightcraft_develop::{BwMix, DevelopSettings, Treatment};
use lightcraft_pipeline::lut::{self, Lut3d};
use serde::{Deserialize, Serialize};

use crate::makernote::MonoFilter;

/// Grid points per LUT axis.
pub const LUT_SIZE: usize = 17;

/// One of the sixteen film looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilmSimId {
    Provia,
    Velvia,
    Astia,
    ClassicChrome,
    ProNegHi,
    ProNegStd,
    ClassicNeg,
    Eterna,
    EternaBleachBypass,
    NostalgicNeg,
    RealaAce,
    Acros,
    AcrosR,
    AcrosG,
    AcrosY,
    Monochrome,
}

/// The catalogue entry of a look.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FilmSimSpec {
    pub id: FilmSimId,
    /// Stable key (`classic_chrome`), the serialised [`FilmSimId`].
    pub key: &'static str,
    /// Display name (`Classic Chrome`).
    pub name: &'static str,
    pub description: &'static str,
    pub monochrome: bool,
}

const fn spec(id: FilmSimId, key: &'static str, name: &'static str, description: &'static str, monochrome: bool) -> FilmSimSpec {
    FilmSimSpec { id, key, name, description, monochrome }
}

/// All looks, in catalogue order.
pub static CATALOG: [FilmSimSpec; 16] = [
    spec(FilmSimId::Provia, "provia", "Provia / Standard", "Balanced neutral colour with a gentle S-curve.", false),
    spec(FilmSimId::Velvia, "velvia", "Velvia / Vivid", "Punchy saturation, deeper greens, blues and magentas, firmer contrast.", false),
    spec(FilmSimId::Astia, "astia", "Astia / Soft", "Smooth skin tones, soft shadow roll-off and a gentle highlight shoulder.", false),
    spec(
        FilmSimId::ClassicChrome,
        "classic_chrome",
        "Classic Chrome",
        "Muted cyans and greens, warm earthy reds and browns, documentary contrast, slightly lifted shadows.",
        false,
    ),
    spec(FilmSimId::ProNegHi, "pro_neg_hi", "PRO Neg. Hi", "Flattering portrait skin with crisp midtone contrast.", false),
    spec(FilmSimId::ProNegStd, "pro_neg_std", "PRO Neg. Std", "Soft, low-contrast studio portrait gradation.", false),
    spec(
        FilmSimId::ClassicNeg,
        "classic_neg",
        "Classic Negative",
        "Colour-negative character: teal-leaning greens, warm amber highlights, cool deep shadows, strong contrast.",
        false,
    ),
    spec(FilmSimId::Eterna, "eterna", "ETERNA / Cinema", "Flat, wide-latitude cinema curve with muted colour and soft highlights.", false),
    spec(
        FilmSimId::EternaBleachBypass,
        "eterna_bleach_bypass",
        "ETERNA Bleach Bypass",
        "High contrast with heavily desaturated, metallic colour.",
        false,
    ),
    spec(FilmSimId::NostalgicNeg, "nostalgic_neg", "Nostalgic Neg.", "Warm amber-orange highlights and rich, lifted shadows.", false),
    spec(FilmSimId::RealaAce, "reala_ace", "REALA ACE", "Faithful colour with crisp tonal depth.", false),
    spec(FilmSimId::Acros, "acros", "ACROS", "Rich monochrome: deep blacks, crisp midtone separation, smooth highlights.", true),
    spec(FilmSimId::AcrosR, "acros_r", "ACROS + R Filter", "Monochrome through a red filter: dark skies, luminous skin and reds.", true),
    spec(FilmSimId::AcrosG, "acros_g", "ACROS + G Filter", "Monochrome through a green filter: flattering portraits, lighter foliage.", true),
    spec(FilmSimId::AcrosY, "acros_y", "ACROS + Ye Filter", "Monochrome through a yellow filter: gentle sky contrast.", true),
    spec(FilmSimId::Monochrome, "monochrome", "Monochrome", "Clean, neutral black and white.", true),
];

impl FilmSimId {
    /// All looks, in catalogue order.
    pub const ALL: [FilmSimId; 16] = [
        FilmSimId::Provia,
        FilmSimId::Velvia,
        FilmSimId::Astia,
        FilmSimId::ClassicChrome,
        FilmSimId::ProNegHi,
        FilmSimId::ProNegStd,
        FilmSimId::ClassicNeg,
        FilmSimId::Eterna,
        FilmSimId::EternaBleachBypass,
        FilmSimId::NostalgicNeg,
        FilmSimId::RealaAce,
        FilmSimId::Acros,
        FilmSimId::AcrosR,
        FilmSimId::AcrosG,
        FilmSimId::AcrosY,
        FilmSimId::Monochrome,
    ];

    fn index(self) -> usize {
        self as usize
    }

    pub fn spec(self) -> &'static FilmSimSpec {
        &CATALOG[self.index()]
    }

    pub fn key(self) -> &'static str {
        self.spec().key
    }

    pub fn name(self) -> &'static str {
        self.spec().name
    }

    pub fn description(self) -> &'static str {
        self.spec().description
    }

    pub fn is_monochrome(self) -> bool {
        self.spec().monochrome
    }

    /// The look for a key (`classic_chrome`), its kebab form (`classic-chrome`) or its profile id
    /// (`lut:fuji-classic-chrome`); ASCII case is ignored.
    pub fn from_key(text: &str) -> Option<FilmSimId> {
        let t = text.trim();
        let t = t.strip_prefix("lut:fuji-").unwrap_or(t);
        FilmSimId::ALL.into_iter().find(|s| s.key().eq_ignore_ascii_case(t) || s.key().replace('_', "-").eq_ignore_ascii_case(t))
    }

    /// The pipeline profile id of this look (`lut:fuji-classic-chrome`).
    pub fn lut_profile_id(self) -> &'static str {
        match self {
            FilmSimId::Provia => "lut:fuji-provia",
            FilmSimId::Velvia => "lut:fuji-velvia",
            FilmSimId::Astia => "lut:fuji-astia",
            FilmSimId::ClassicChrome => "lut:fuji-classic-chrome",
            FilmSimId::ProNegHi => "lut:fuji-pro-neg-hi",
            FilmSimId::ProNegStd => "lut:fuji-pro-neg-std",
            FilmSimId::ClassicNeg => "lut:fuji-classic-neg",
            FilmSimId::Eterna => "lut:fuji-eterna",
            FilmSimId::EternaBleachBypass => "lut:fuji-eterna-bleach-bypass",
            FilmSimId::NostalgicNeg => "lut:fuji-nostalgic-neg",
            FilmSimId::RealaAce => "lut:fuji-reala-ace",
            FilmSimId::Acros => "lut:fuji-acros",
            FilmSimId::AcrosR => "lut:fuji-acros-r",
            FilmSimId::AcrosG => "lut:fuji-acros-g",
            FilmSimId::AcrosY => "lut:fuji-acros-y",
            FilmSimId::Monochrome => "lut:fuji-monochrome",
        }
    }

    /// Build this look's 17³ LUT (display sRGB in and out).
    pub fn generate_lut(self) -> Lut3d {
        let look = self.look();
        let n = LUT_SIZE;
        let step = 1.0 / (n - 1) as f32;
        let mut data = Vec::with_capacity(n * n * n);
        // red changes fastest (`.cube` order, as `Lut3d::apply` indexes)
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    data.push(look.apply([r as f32 * step, g as f32 * step, b as f32 * step]));
                }
            }
        }
        Lut3d { size: n, data, domain_min: [0.0; 3], domain_max: [1.0; 3], title: Some(format!("FujiCraft {}", self.name())) }
    }

    /// Apply this look to `settings`: register the LUTs, select this look's profile at `amount` percent
    /// (0..200; not a number: 100), and set the treatment. The monochrome looks switch to B&W with their
    /// filter's B&W mix, and the ACROS looks add a fine grain when the photo has none.
    pub fn apply_to_settings(self, settings: &mut DevelopSettings, amount: f32) {
        register_all_luts();
        settings.profile.id = self.lut_profile_id().to_string();
        settings.profile.amount = if amount.is_finite() { f64::from(amount.clamp(0.0, 200.0)) } else { 100.0 };
        if !self.is_monochrome() {
            settings.treatment = Treatment::Color;
            return;
        }
        settings.treatment = Treatment::Bw;
        settings.bw_mix = self.filter().and_then(filter_mix).unwrap_or_default();
        let acros = matches!(self, FilmSimId::Acros | FilmSimId::AcrosR | FilmSimId::AcrosG | FilmSimId::AcrosY);
        if acros && settings.grain.amount == 0.0 {
            settings.grain.amount = 12.0;
            settings.grain.size = 20.0;
            settings.grain.roughness = 45.0;
        }
    }

    /// The colour filter of a filtered monochrome look.
    pub fn filter(self) -> Option<MonoFilter> {
        match self {
            FilmSimId::AcrosR => Some(MonoFilter::Red),
            FilmSimId::AcrosG => Some(MonoFilter::Green),
            FilmSimId::AcrosY => Some(MonoFilter::Yellow),
            _ => None,
        }
    }
}

/// The B&W mix that stands in for a colour filter (`None` for sepia, which is a toning, not a filter).
pub fn filter_mix(filter: MonoFilter) -> Option<BwMix> {
    let mix = |v: [f64; 8]| BwMix { red: v[0], orange: v[1], yellow: v[2], green: v[3], aqua: v[4], blue: v[5], purple: v[6], magenta: v[7] };
    match filter {
        MonoFilter::Red => Some(mix([40.0, 30.0, 10.0, -25.0, -35.0, -50.0, -20.0, 10.0])),
        MonoFilter::Yellow => Some(mix([10.0, 20.0, 25.0, 5.0, -15.0, -30.0, -10.0, 0.0])),
        MonoFilter::Green => Some(mix([-20.0, -10.0, 15.0, 35.0, 15.0, -10.0, -15.0, -20.0])),
        MonoFilter::Sepia => None,
    }
}

/// The generated LUTs, in [`FilmSimId::ALL`] order.
fn generated() -> &'static [Lut3d] {
    static LUTS: OnceLock<Vec<Lut3d>> = OnceLock::new();
    LUTS.get_or_init(|| FilmSimId::ALL.iter().map(|s| s.generate_lut()).collect())
}

/// Make all sixteen looks available to renders as `lut:fuji-…` profiles. Idempotent: a profile already
/// registered with the same table is left alone; a missing or different one is (re)registered. Returns the
/// number of looks.
pub fn register_all_luts() -> usize {
    for (sim, table) in FilmSimId::ALL.iter().zip(generated()) {
        let id = sim.lut_profile_id();
        if lut::get(id).is_none_or(|have| *have != *table) {
            lut::register(id, table.clone());
        }
    }
    FilmSimId::ALL.len()
}

/// A hue family: chroma scale, hue rotation (degrees) and lightness shift around `hue`.
#[derive(Clone, Copy)]
struct Band {
    /// OkLCh hue, degrees.
    hue: f32,
    /// Gaussian width, degrees.
    width: f32,
    /// Added to the chroma multiplier at the band centre.
    chroma: f32,
    /// Hue rotation at the band centre, degrees.
    shift: f32,
    /// OkLab lightness change at the band centre, for fully saturated colour.
    light: f32,
}

/// A [`Band`] as a struct literal, so `&[band!(…)]` is promoted to a `'static` slice.
macro_rules! band {
    ($hue:expr, $width:expr, $chroma:expr, $shift:expr, $light:expr) => {
        Band { hue: $hue, width: $width, chroma: $chroma, shift: $shift, light: $light }
    };
}

/// The parameters of a look.
#[derive(Clone, Copy)]
struct Look {
    /// S-curve strength about `pivot` (0: none; negative flattens).
    contrast: f32,
    /// Midtone lift before the S-curve (negative darkens).
    mid: f32,
    /// Output lightness of black and white.
    black: f32,
    white: f32,
    /// Global chroma multiplier.
    chroma: f32,
    bands: &'static [Band],
    /// OkLab (a, b) added in the shadows and in the highlights.
    shadow_tint: [f32; 2],
    highlight_tint: [f32; 2],
    /// Monochrome: weights of linear R, G, B (summing to 1).
    mono: Option<[f32; 3]>,
}

const PIVOT: f32 = 0.58;

const BASE: Look =
    Look { contrast: 0.0, mid: 0.0, black: 0.0, white: 1.0, chroma: 1.0, bands: &[], shadow_tint: [0.0; 2], highlight_tint: [0.0; 2], mono: None };

const ACROS_TONE: Look = Look { contrast: 0.30, mid: -0.04, ..BASE };

impl FilmSimId {
    fn look(self) -> Look {
        match self {
            FilmSimId::Provia => Look { contrast: 0.12, chroma: 1.06, ..BASE },
            FilmSimId::Velvia => Look {
                contrast: 0.28,
                mid: -0.04,
                chroma: 1.30,
                bands: &[
                    band!(25.0, 20.0, 0.10, 0.0, 0.0),
                    band!(140.0, 30.0, 0.15, -4.0, -0.02),
                    band!(255.0, 30.0, 0.15, 4.0, -0.03),
                    band!(330.0, 25.0, 0.15, 0.0, 0.0),
                ],
                ..BASE
            },
            FilmSimId::Astia => Look {
                contrast: 0.06,
                mid: 0.04,
                white: 0.995,
                chroma: 1.08,
                bands: &[band!(55.0, 20.0, -0.05, 2.0, 0.01), band!(140.0, 30.0, 0.05, 0.0, 0.0), band!(250.0, 35.0, 0.08, 0.0, 0.0)],
                ..BASE
            },
            FilmSimId::ClassicChrome => Look {
                contrast: 0.20,
                mid: -0.03,
                black: 0.03,
                chroma: 0.78,
                bands: &[
                    band!(28.0, 22.0, 0.05, 6.0, -0.03),
                    band!(105.0, 20.0, -0.10, 0.0, 0.0),
                    band!(140.0, 35.0, -0.25, -6.0, -0.02),
                    band!(220.0, 40.0, -0.20, -8.0, 0.0),
                ],
                highlight_tint: [0.0, 0.006],
                ..BASE
            },
            FilmSimId::ProNegHi => Look {
                contrast: 0.18,
                mid: 0.01,
                chroma: 0.95,
                bands: &[band!(28.0, 20.0, 0.05, 0.0, 0.0), band!(55.0, 22.0, -0.04, 2.0, 0.01)],
                ..BASE
            },
            FilmSimId::ProNegStd => {
                Look { contrast: -0.06, mid: 0.03, black: 0.01, white: 0.99, chroma: 0.86, bands: &[band!(55.0, 22.0, -0.06, 2.0, 0.01)], ..BASE }
            }
            FilmSimId::ClassicNeg => Look {
                contrast: 0.32,
                mid: -0.05,
                black: 0.015,
                chroma: 0.88,
                bands: &[
                    band!(28.0, 22.0, 0.05, -4.0, 0.0),
                    band!(105.0, 25.0, -0.10, -6.0, 0.0),
                    band!(140.0, 35.0, -0.18, 18.0, -0.03),
                    band!(250.0, 30.0, -0.10, -6.0, 0.0),
                ],
                shadow_tint: [-0.012, -0.016],
                highlight_tint: [0.006, 0.022],
                ..BASE
            },
            FilmSimId::Eterna => Look {
                contrast: -0.22,
                mid: 0.03,
                black: 0.035,
                white: 0.97,
                chroma: 0.70,
                bands: &[band!(140.0, 30.0, -0.05, 5.0, 0.0), band!(220.0, 40.0, -0.08, -4.0, 0.0)],
                shadow_tint: [-0.004, -0.004],
                ..BASE
            },
            FilmSimId::EternaBleachBypass => {
                Look { contrast: 0.48, mid: -0.06, chroma: 0.38, shadow_tint: [-0.006, -0.008], highlight_tint: [0.0, 0.002], ..BASE }
            }
            FilmSimId::NostalgicNeg => Look {
                contrast: 0.08,
                mid: 0.02,
                black: 0.04,
                chroma: 0.95,
                bands: &[band!(60.0, 30.0, 0.10, -3.0, 0.0), band!(245.0, 35.0, -0.15, 0.0, 0.0)],
                shadow_tint: [0.006, 0.008],
                highlight_tint: [0.012, 0.030],
                ..BASE
            },
            FilmSimId::RealaAce => Look { contrast: 0.20, mid: -0.01, chroma: 1.02, bands: &[band!(140.0, 30.0, -0.04, 2.0, 0.0)], ..BASE },
            FilmSimId::Acros => Look { mono: Some([0.25, 0.68, 0.07]), ..ACROS_TONE },
            FilmSimId::AcrosR => Look { mono: Some([0.58, 0.37, 0.05]), ..ACROS_TONE },
            FilmSimId::AcrosG => Look { mono: Some([0.18, 0.74, 0.08]), ..ACROS_TONE },
            FilmSimId::AcrosY => Look { mono: Some([0.38, 0.56, 0.06]), ..ACROS_TONE },
            FilmSimId::Monochrome => Look { contrast: 0.12, mono: Some([0.2126, 0.7152, 0.0722]), ..BASE },
        }
    }
}

/// Linear sRGB ↔ linear Rec.2020 (the space of `lightcraft_color`'s OkLab).
fn matrices() -> &'static ([[f32; 3]; 3], [[f32; 3]; 3]) {
    static M: OnceLock<([[f32; 3]; 3], [[f32; 3]; 3])> = OnceLock::new();
    M.get_or_init(|| {
        let to_2020 = REC2020.to_xyz().inverse().unwrap_or(Mat3::IDENTITY).mul(&SRGB.to_xyz());
        // both are constant, invertible primaries matrices: the identity fallback cannot happen
        let from_2020 = to_2020.inverse().unwrap_or(Mat3::IDENTITY);
        (to_2020.to_f32(), from_2020.to_f32())
    })
}

fn mul(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Signed difference of two hues in degrees, −180..180.
fn hue_diff(a: f32, b: f32) -> f32 {
    (a - b + 540.0).rem_euclid(360.0) - 180.0
}

impl Look {
    /// The tone curve on OkLab lightness: monotonic, 0 → `black`, 1 → `white`.
    fn tone(&self, l: f32) -> f32 {
        let x = l.clamp(0.0, 1.0);
        // rational midtone lift: monotonic for mid > −1, fixes 0 and 1
        let x = x * (1.0 + self.mid) / (1.0 + self.mid * x);
        let k = (1.0 + self.contrast).max(0.3);
        let x = if x < PIVOT { PIVOT * (x / PIVOT).powf(k) } else { 1.0 - (1.0 - PIVOT) * ((1.0 - x) / (1.0 - PIVOT)).powf(k) };
        self.black + (self.white - self.black) * x
    }

    /// One display-encoded sRGB colour through the look.
    fn apply(&self, srgb: [f32; 3]) -> [f32; 3] {
        let (to_2020, from_2020) = matrices();
        let lin = srgb.map(|v| srgb_to_linear(v.clamp(0.0, 1.0)));
        if let Some(w) = self.mono {
            let y = (w[0] * lin[0] + w[1] * lin[1] + w[2] * lin[2]).clamp(0.0, 1.0);
            let l = self.tone(y.cbrt());
            let v = linear_to_srgb((l * l * l).clamp(0.0, 1.0)).clamp(0.0, 1.0);
            return [v; 3];
        }
        let lch = lab_to_lch(oklab_from_2020(mul(to_2020, lin)));
        let (l, c, h) = (lch[0], lch[1], lch[2]);
        let hue = h.to_degrees();
        let (mut chroma, mut shift, mut light) = (self.chroma, 0.0f32, 0.0f32);
        for b in self.bands {
            let d = hue_diff(hue, b.hue) / b.width;
            let w = (-0.5 * d * d).exp();
            chroma += w * b.chroma;
            shift += w * b.shift;
            light += w * b.light;
        }
        // lightness shifts act on coloured pixels only: the neutral axis keeps the tone curve
        let colourfulness = (c / 0.15).min(1.0);
        let l_out = (self.tone(l) + light * colourfulness).clamp(0.0, 1.0);
        let c_out = (c * chroma.max(0.0)).max(0.0);
        let h_out = h + shift.to_radians();
        let shadows = 1.0 - smoothstep(0.0, 0.6, l_out);
        let highlights = smoothstep(0.55, 1.0, l_out);
        let mut lab = lch_to_lab([l_out, c_out, h_out]);
        lab[1] += self.shadow_tint[0] * shadows + self.highlight_tint[0] * highlights;
        lab[2] += self.shadow_tint[1] * shadows + self.highlight_tint[1] * highlights;
        let rgb = gamut_map(lab, from_2020);
        rgb.map(|v| linear_to_srgb(v.clamp(0.0, 1.0)).clamp(0.0, 1.0))
    }
}

/// Linear sRGB for OkLab `lab`, its chroma reduced (lightness and hue kept) until it fits `[0, 1]`.
fn gamut_map(lab: [f32; 3], from_2020: &[[f32; 3]; 3]) -> [f32; 3] {
    const EPS: f32 = 1e-5;
    let rgb_of = |lab: [f32; 3]| mul(from_2020, oklab_to_2020(lab));
    let fits = |rgb: [f32; 3]| rgb.iter().all(|v| (-EPS..=1.0 + EPS).contains(v));
    let rgb = rgb_of(lab);
    if fits(rgb) {
        return rgb;
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..14 {
        let mid = 0.5 * (lo + hi);
        if fits(rgb_of([lab[0], lab[1] * mid, lab[2] * mid])) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    rgb_of([lab[0], lab[1] * lo, lab[2] * lo])
}
