//! Camera recipe queries and undoable film-look edits.

use std::path::Path;

use lightcraft_catalog::{PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use lightcraft_fujicraft::{CameraVendorAdapter, FilmSimId, FujiCraftAdapter, FujiRecipe, apply_in_camera_recipe, inspect_file};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_active, photo_id, str_param};
use crate::{Result, Session};

const INSPECT: &str = "fuji.inspect";
const APPLY: &str = "fuji.apply_sim";
const MATCH: &str = "fuji.match_recipe";
const APPLY_LABEL: &str = "Apply Film Look";
const MATCH_LABEL: &str = "Match Camera Recipe";

fn list_sims(_: &mut Session, _: &Value) -> Result<Value> {
    let adapter = FujiCraftAdapter;
    let sims: Vec<_> = FilmSimId::ALL
        .into_iter()
        .map(|sim| {
            json!({
                "id": sim.key(),
                "name": sim.name(),
                "lut_profile_id": sim.lut_profile_id(),
                "category": if sim.is_monochrome() { "monochrome" } else { "color" },
                "monochrome": sim.is_monochrome(),
            })
        })
        .collect();
    Ok(json!({"adapter": adapter.id(), "name": adapter.name(), "vendor": adapter.vendor(), "sims": sims}))
}

fn recipe(s: &Session, id: PhotoId, command: &str) -> Result<FujiRecipe> {
    let photo = s.catalog.photo(id).ok_or_else(|| bad(command, format!("no such photo {}", id.0)))?;
    let Source::File { path } = &photo.source else {
        return Err(bad(command, "the photo has no source file"));
    };
    let path = Path::new(path);
    let metadata = path.metadata().map_err(|e| bad(command, format!("cannot read source file: {e}")))?;
    if !metadata.is_file() {
        return Err(bad(command, "the photo's source is not a regular file"));
    }
    inspect_file(path).map_err(|e| bad(command, e.to_string()))
}

fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let id = photo_id(p, INSPECT)?.or_else(|| s.active()).ok_or_else(|| bad(INSPECT, "no active photo"))?;
    serde_json::to_value(recipe(s, id, INSPECT)?).map_err(|e| bad(INSPECT, e.to_string()))
}

fn commit(s: &mut Session, id: PhotoId, settings: DevelopSettings, label: &str, command: &str) -> Result<()> {
    // One photo and one History step, even if Auto Sync is on or an interaction is in progress.
    let op = s.develop_op(id, settings, label).ok_or_else(|| bad(command, "no such photo"))?;
    s.commit(label, op)
}

fn apply_sim(s: &mut Session, p: &Value) -> Result<Value> {
    let key = str_param(p, "sim").ok_or_else(|| bad(APPLY, "`sim` must be a film look id (see fuji.list_sims)"))?;
    let sim = FilmSimId::from_key(key).ok_or_else(|| bad(APPLY, format!("unknown film look `{key}` (see fuji.list_sims)")))?;
    let amount = match p.get("amount") {
        None | Some(Value::Null) => 100.0,
        Some(value) => value.as_f64().filter(|n| (0.0..=200.0).contains(n)).ok_or_else(|| bad(APPLY, "`amount` must be 0..200"))?,
    };
    let id = s.active().ok_or_else(|| bad(APPLY, "no active photo"))?;
    let mut settings = (*s.develop_of(id).ok_or_else(|| bad(APPLY, "no such photo"))?).clone();
    sim.apply_to_settings(&mut settings, amount as f32);
    let result = json!({"sim": sim.key(), "lut_profile_id": sim.lut_profile_id(), "amount": settings.profile.amount});
    commit(s, id, settings, APPLY_LABEL, APPLY)?;
    Ok(result)
}

fn match_recipe(s: &mut Session, _: &Value) -> Result<Value> {
    let id = s.active().ok_or_else(|| bad(MATCH, "no active photo"))?;
    let recipe = recipe(s, id, MATCH)?;
    let mut settings = (*s.develop_of(id).ok_or_else(|| bad(MATCH, "no such photo"))?).clone();
    let patch = apply_in_camera_recipe(&recipe, &mut settings);
    let result = serde_json::to_value(patch).map_err(|e| bad(MATCH, e.to_string()))?;
    commit(s, id, settings, MATCH_LABEL, MATCH)?;
    Ok(result)
}

pub(super) fn specs() -> [CommandSpec; 4] {
    [
        cmd!(read "fuji.list_sims", "List Film Looks", [], None, "{} → {adapter, name, vendor, sims: [{id, name, lut_profile_id, category, monochrome}]}", always, list_sims),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(read "fuji.inspect", "Inspect Camera Recipe", [], None, "{id?: photo id (default: active)} → recipe from the source file's Fujifilm MakerNote", has_active, inspect)
        },
        cmd!(
            "fuji.apply_sim",
            "Apply Film Look",
            [],
            None,
            "{sim: film look id (see fuji.list_sims), amount?: 0..200 (default 100)} — apply to the active photo",
            has_active,
            apply_sim
        ),
        cmd!(
            "fuji.match_recipe",
            "Match Camera Recipe",
            [],
            None,
            "{} — approximate the active photo's recorded recipe; returns the film look, applied controls and unmatched settings",
            has_active,
            match_recipe
        ),
    ]
}
