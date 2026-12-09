//! Match an in-camera Fujifilm recipe: turn a [`FujiRecipe`] into LightCraft develop settings.
//!
//! The film simulation becomes its `lut:fuji-…` profile ([`FilmSimId::apply_to_settings`]); the other
//! camera settings map conservatively onto LightCraft's own controls, each set through
//! [`lightcraft_develop::controls::set`], so every value is kept inside its control's range. The mapping
//! is ours: a camera step is a fixed slider distance, chosen to land near the camera's intent without
//! claiming to reproduce its rendering. Anything the recipe records but this does not reproduce is listed
//! in [`RecipePatch::not_matched`], never silently dropped.

use lightcraft_develop::{DevelopSettings, Treatment, WbMode, controls};
use serde::Serialize;

use crate::makernote::{EffectLevel, FujiRecipe, GrainLevel, GrainSize, MonoFilter};
use crate::sims::{FilmSimId, filter_mix, register_all_luts};

/// Slider distance of one highlight / shadow tone step.
const TONE_STEP: f64 = 12.5;
/// Slider distance of one colour step.
const SATURATION_STEP: f64 = 8.0;
/// Slider distance of one clarity step.
const CLARITY_STEP: f64 = 10.0;
/// Sharpening amount at the camera's 0, and per step.
const SHARPEN_BASE: f64 = 40.0;
const SHARPEN_STEP: f64 = 10.0;
/// Mireds of temperature and units of tint per white balance shift step.
const WB_MIRED_STEP: f64 = 3.0;
const WB_TINT_STEP: f64 = 1.5;

/// One control the recipe set.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ControlChange {
    /// Control id (`light.highlights`), as `develop.set` addresses it.
    pub control: String,
    /// The value set, after clamping to the control's range.
    pub value: f64,
    /// Which camera setting it comes from.
    pub reason: String,
}

/// What [`apply_in_camera_recipe`] did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RecipePatch {
    /// The look applied.
    pub film_sim: FilmSimId,
    pub film_sim_name: String,
    /// False when the file recorded no known film simulation and the default (Provia / Standard) was used.
    pub film_sim_detected: bool,
    /// The profile now selected.
    pub profile_id: String,
    pub treatment: Treatment,
    /// Every control set, in order.
    pub changes: Vec<ControlChange>,
    /// Camera settings the file records that were not reproduced, with the reason.
    pub not_matched: Vec<String>,
    /// A readable summary: the look, then one line per change and per setting not matched.
    pub explanation: String,
}

struct Builder<'a> {
    settings: &'a mut DevelopSettings,
    changes: Vec<ControlChange>,
    not_matched: Vec<String>,
}

impl Builder<'_> {
    fn set(&mut self, control: &str, value: f64, reason: impl Into<String>) {
        if controls::set(self.settings, control, value) {
            let value = controls::get(self.settings, control).unwrap_or(value);
            self.changes.push(ControlChange { control: control.to_string(), value, reason: reason.into() });
        }
    }
}

/// Apply `recipe` to `settings` and report what changed. Pure and deterministic: the same recipe on the
/// same settings gives the same result. Registers the film looks first.
pub fn apply_in_camera_recipe(recipe: &FujiRecipe, settings: &mut DevelopSettings) -> RecipePatch {
    register_all_luts();
    let sim = recipe.film_sim.unwrap_or(FilmSimId::Provia);
    sim.apply_to_settings(settings, 100.0);
    let mut b = Builder { settings, changes: Vec::new(), not_matched: Vec::new() };
    b.changes.push(ControlChange {
        control: "profile.amount".into(),
        value: b.settings.profile.amount,
        reason: format!("film simulation {} at full strength", sim.name()),
    });
    if recipe.film_sim.is_none() {
        let what = match recipe.film_mode_raw {
            Some(code) => format!("film mode code {code:#06x} has no look here"),
            None => "the file records no film simulation".into(),
        };
        b.not_matched.push(format!("Film simulation: {what}; Provia / Standard used."));
    }
    mono_filter(&mut b, sim, recipe.mono_filter);
    tone(&mut b, recipe);
    color(&mut b, recipe, sim);
    detail(&mut b, recipe, sim);
    white_balance(&mut b, recipe);

    let explanation = explain(sim, recipe.film_sim.is_some(), &b.changes, &b.not_matched);
    RecipePatch {
        film_sim: sim,
        film_sim_name: sim.name().to_string(),
        film_sim_detected: recipe.film_sim.is_some(),
        profile_id: b.settings.profile.id.clone(),
        treatment: b.settings.treatment,
        changes: b.changes,
        not_matched: b.not_matched,
        explanation,
    }
}

/// The B&W mix of a filtered monochrome look (the ACROS filters are set by the look itself).
fn mono_filter(b: &mut Builder, sim: FilmSimId, filter: Option<MonoFilter>) {
    if !sim.is_monochrome() {
        return;
    }
    let filter = filter.or(sim.filter());
    match filter.map(|f| (f, filter_mix(f))) {
        Some((f, Some(mix))) => {
            let bands = ["red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta"];
            for (band, v) in bands.iter().zip(mix.bands()) {
                b.set(&format!("bw.{band}"), v, format!("{f:?} filter"));
            }
        }
        Some((MonoFilter::Sepia, None)) => b.not_matched.push("Sepia toning: not reproduced; the photo stays neutral black and white.".into()),
        _ => {}
    }
}

fn tone(b: &mut Builder, r: &FujiRecipe) {
    let dr_offset = match r.dynamic_range {
        Some(200) => -10.0,
        Some(400) => -20.0,
        _ => 0.0,
    };
    if r.highlight_tone.is_some() || dr_offset != 0.0 {
        let h = f64::from(r.highlight_tone.unwrap_or(0.0));
        let reason = match (r.highlight_tone, r.dynamic_range) {
            (Some(h), Some(dr @ (200 | 400))) => format!("highlight tone {h:+} and DR{dr}"),
            (Some(h), _) => format!("highlight tone {h:+}"),
            (None, dr) => format!("DR{}", dr.unwrap_or(100)),
        };
        b.set("light.highlights", h * TONE_STEP + dr_offset, reason);
    }
    if let Some(s) = r.shadow_tone {
        b.set("light.shadows", -f64::from(s) * TONE_STEP, format!("shadow tone {s:+}"));
    }
    if let Some(c) = r.clarity_step {
        b.set("effects.clarity", f64::from(c) * CLARITY_STEP, format!("clarity {c:+}"));
    }
}

fn color(b: &mut Builder, r: &FujiRecipe, sim: FilmSimId) {
    if sim.is_monochrome() {
        for (level, name) in [(r.color_chrome, "Color chrome effect"), (r.color_chrome_fx_blue, "Color chrome FX blue")] {
            if matches!(level, Some(EffectLevel::Weak | EffectLevel::Strong)) {
                b.not_matched.push(format!("{name}: not applied to a monochrome look."));
            }
        }
        return;
    }
    if let Some(s) = r.saturation_step {
        b.set("color.saturation", f64::from(s) * SATURATION_STEP, format!("colour {s:+}"));
    }
    if let Some(k) = effect_strength(r.color_chrome) {
        // deeper tones in strongly coloured areas: darker and slightly richer warm, green and magenta bands
        for band in ["red", "orange", "yellow", "green", "purple", "magenta"] {
            b.set(&format!("mixer.{band}.lum"), -5.0 * k, "color chrome effect");
            b.set(&format!("mixer.{band}.sat"), 3.0 * k, "color chrome effect");
        }
    }
    if let Some(k) = effect_strength(r.color_chrome_fx_blue) {
        b.set("mixer.blue.lum", -8.0 * k, "color chrome FX blue");
        b.set("mixer.aqua.lum", -4.0 * k, "color chrome FX blue");
        b.set("mixer.blue.sat", 5.0 * k, "color chrome FX blue");
    }
}

/// 1 for weak, 2 for strong, `None` when off or not recorded.
fn effect_strength(level: Option<EffectLevel>) -> Option<f64> {
    match level? {
        EffectLevel::Off => None,
        EffectLevel::Weak => Some(1.0),
        EffectLevel::Strong => Some(2.0),
    }
}

fn detail(b: &mut Builder, r: &FujiRecipe, sim: FilmSimId) {
    if let Some(k) = r.sharpness_step {
        b.set("detail.sharpenAmount", SHARPEN_BASE + f64::from(k) * SHARPEN_STEP, format!("sharpness {k:+}"));
    }
    let size = match r.grain_size {
        Some(GrainSize::Small) => 20.0,
        Some(GrainSize::Large) => 45.0,
        None => 25.0,
    };
    let size_name = r.grain_size.map(|s| format!(", {s:?}").to_lowercase()).unwrap_or_default();
    match r.grain_roughness {
        Some(GrainLevel::Off) => {
            // the ACROS looks keep their own fine grain: the camera's grain effect is on top of it
            if sim.filter().is_none() && sim != FilmSimId::Acros {
                b.set("grain.amount", 0.0, "grain effect off");
            }
        }
        Some(level @ (GrainLevel::Weak | GrainLevel::Strong)) => {
            let (amount, roughness, name) = if level == GrainLevel::Weak { (25.0, 40.0, "weak") } else { (50.0, 65.0, "strong") };
            b.set("grain.amount", amount, format!("grain effect {name}{size_name}"));
            b.set("grain.roughness", roughness, format!("grain effect {name}"));
            b.set("grain.size", size, format!("grain effect {name}{size_name}"));
        }
        None => {}
    }
}

/// The camera's white balance shift, applied relative to the current white balance: the red axis warms
/// (lower mireds) and the blue axis cools; both together add magenta, both negative add green.
fn white_balance(b: &mut Builder, r: &FujiRecipe) {
    let (red, blue) = (r.wb_shift_red.unwrap_or(0), r.wb_shift_blue.unwrap_or(0));
    if red == 0 && blue == 0 {
        return;
    }
    let reason = format!("white balance shift R{red:+} B{blue:+}");
    let temp = b.settings.wb.temp;
    let mired = 1e6 / if temp.is_finite() && temp > 0.0 { temp } else { 6500.0 };
    let shifted = mired - f64::from(red - blue) * WB_MIRED_STEP;
    if shifted > 0.0 {
        b.set("wb.temp", 1e6 / shifted, reason.clone());
    }
    let tint = b.settings.wb.tint;
    b.set("wb.tint", tint + f64::from(red + blue) * WB_TINT_STEP, reason);
    b.settings.wb.mode = WbMode::Custom;
}

fn explain(sim: FilmSimId, detected: bool, changes: &[ControlChange], not_matched: &[String]) -> String {
    let source = if detected { "from the file" } else { "default" };
    let mut out = format!("{} ({source}): profile {}", sim.name(), sim.lut_profile_id());
    for c in changes {
        out.push_str(&format!("\n- {} = {}: {}", c.control, c.value, c.reason));
    }
    for n in not_matched {
        out.push_str(&format!("\n- not matched: {n}"));
    }
    out
}
