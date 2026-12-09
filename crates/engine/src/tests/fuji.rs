use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value as TiffValue, tags};
use lightcraft_catalog::PhotoId;
use lightcraft_codecs::{EncodeImage, EncodeMeta, encode_jpeg};
use lightcraft_develop::{Treatment, controls};
use serde_json::json;

use super::{Session, active_dev, demo, xmp::temp_dir};

#[test]
fn list_sims_is_read_only_and_its_profiles_are_selectable() {
    let mut s = demo();
    let listed = s.execute("fuji.list_sims", &json!({})).unwrap();
    assert_eq!(listed["adapter"], "io.github.il-figlio.fujicraft");
    assert!(s.journal.is_empty());
    let sims = listed["sims"].as_array().unwrap();
    assert_eq!(sims.len(), 16);
    for sim in sims {
        let profile = sim["lut_profile_id"].as_str().unwrap();
        s.execute("develop.profile", &json!({"id": profile})).unwrap();
        assert_eq!(active_dev(&s).profile.id, profile);
        assert!(lightcraft_pipeline::lut::get(profile).is_some(), "{profile} must be registered for rendering");
    }
}

#[test]
fn apply_sim_validates_amount_and_undoes_treatment_with_the_profile() {
    let mut s = demo();
    let before = active_dev(&s);
    for p in [json!({"sim": "unknown"}), json!({"sim": "acros_r", "amount": 201}), json!({"sim": "acros_r", "amount": "50"})] {
        assert!(s.execute("fuji.apply_sim", &p).is_err());
    }
    assert_eq!(active_dev(&s), before);
    assert!(s.journal.is_empty() && s.undo.is_empty());

    let params = json!({"sim": "acros_r", "amount": 65});
    s.execute("fuji.apply_sim", &params).unwrap();
    let after = active_dev(&s);
    assert_eq!(after.profile.id, "lut:fuji-acros-r");
    assert_eq!(after.profile.amount, 65.0);
    assert_eq!(after.treatment, Treatment::Bw);
    assert_eq!(s.journal.last(), Some(&("fuji.apply_sim".into(), params)));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s), before);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(active_dev(&s), after);

    s.execute("fuji.apply_sim", &json!({"sim": "classic_chrome"})).unwrap();
    assert_eq!(active_dev(&s).treatment, Treatment::Color);
    assert_eq!(active_dev(&s).profile.amount, 100.0);
}

// Original synthetic JPEG: solid RGB pixels, with a minimal TIFF EXIF block and camera settings.
fn camera_jpeg() -> Vec<u8> {
    let mut note = b"FUJIFILM".to_vec();
    note.extend(12u32.to_le_bytes());
    let fields = [(0x100f_u16, 9u16, 2000i32), (0x1041, 9, -16), (0x1047, 9, 64), (0x1048, 9, 32), (0x1401, 3, 0x600)];
    note.extend((fields.len() as u16).to_le_bytes());
    for (tag, ty, value) in fields {
        note.extend(tag.to_le_bytes());
        note.extend(ty.to_le_bytes());
        note.extend(1u32.to_le_bytes());
        note.extend(value.to_le_bytes());
    }
    note.extend(0u32.to_le_bytes());
    let mut exif = IfdBuilder::new();
    exif.set(tags::MAKER_NOTE, TiffValue::Undefined(note));
    let mut ifd = IfdBuilder::new();
    ifd.set(tags::MAKE, TiffValue::Ascii("FUJIFILM".into()));
    ifd.set_child(tags::EXIF_IFD, exif);
    let exif = TiffWriter { order: ByteOrder::Little, bigtiff: false }.write(&[ifd]).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(16, 16, |_, _| [25, 130, 204, 255]);
    encode_jpeg(&EncodeImage::rgba8(&img), 90, Default::default(), &EncodeMeta { exif: Some(&exif), ..Default::default() }).unwrap()
}

#[test]
fn inspect_and_match_use_the_source_but_only_match_edits_it() {
    let dir = temp_dir("fuji-recipe");
    let jpeg = dir.join("recipe.jpg");
    let original = camera_jpeg();
    std::fs::write(&jpeg, &original).unwrap();
    let mut s = Session::new().with_fs();
    let import = s.execute("library.import", &json!({"paths": [jpeg]})).unwrap();
    let id = import["imported"][0].as_u64().unwrap();
    s.selection = Default::default();
    let journal_len = s.journal.len();
    assert!(s.execute("fuji.inspect", &json!({})).is_err());
    assert!(s.execute("fuji.inspect", &json!({"id": id.to_string()})).is_err());
    let recipe = s.execute("fuji.inspect", &json!({"id": id})).unwrap();
    assert_eq!(recipe["film_sim"], "classic_chrome");
    assert_eq!(s.journal.len(), journal_len);
    assert!(s.active().is_none());

    s.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
    let before = active_dev(&s);
    let photo = PhotoId(id);
    let history = s.catalog.photo(photo).unwrap().history.len();
    let undo = s.undo.len();
    let patch = s.execute("fuji.match_recipe", &json!({})).unwrap();
    let after = active_dev(&s);
    assert_eq!(patch["film_sim"], recipe["film_sim"]);
    assert_eq!(patch["profile_id"], after.profile.id);
    for control in ["light.highlights", "effects.clarity", "grain.amount", "mixer.red.lum"] {
        assert_ne!(controls::get(&before, control), controls::get(&after, control), "{control} must change");
        assert!(patch["changes"].as_array().unwrap().iter().any(|change| change["control"] == control));
    }
    assert_eq!(s.catalog.photo(photo).unwrap().history.len(), history + 1);
    assert_eq!(s.undo.len(), undo + 1);
    assert_eq!(s.journal.last().unwrap().0, "fuji.match_recipe");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s), before);
    assert_eq!(std::fs::read(&jpeg).unwrap(), original);

    std::fs::remove_dir_all(dir).unwrap();
    let lengths = (s.undo.len(), s.journal.len());
    assert!(s.execute("fuji.match_recipe", &json!({})).is_err());
    assert_eq!((s.undo.len(), s.journal.len()), lengths);
    assert_eq!(active_dev(&s), before);
}
