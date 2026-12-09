//! FujiCraft integration tests: synthetic RAF / JPEG MakerNote parsing, the hostile-input sweep, the film
//! look LUTs, recipe matching and the adapter registry. Every fixture is built here; no camera files.

use std::path::{Path, PathBuf};

use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags};
use lightcraft_develop::{CONTROLS, DevelopSettings, Treatment, controls};
use lightcraft_fujicraft::makernote::MAX_METADATA_BYTES;
use lightcraft_fujicraft::sims::{CATALOG, LUT_SIZE};
use lightcraft_fujicraft::{
    AdapterRegistry, CameraVendorAdapter, EffectLevel, FilmSimId, FujiCraftAdapter, FujiError, FujiRecipe, GrainLevel, GrainSize, LookSummary,
    MonoFilter, RecipePatch, apply_in_camera_recipe, inspect_bytes, inspect_file, register_all_luts,
};
use lightcraft_pipeline::lut::{self, Lut3d};

// ---------------------------------------------------------------------------------------------------
// Fixtures

#[derive(Clone, Copy)]
enum V {
    U16(u16),
    I32(i32),
    I32x2(i32, i32),
}

/// A Fujifilm MakerNote: `FUJIFILM`, IFD offset 12, a little-endian IFD whose out-of-line values are
/// addressed relative to the note start.
fn fuji_note(entries: &[(u16, V)]) -> Vec<u8> {
    let mut entries = entries.to_vec();
    entries.sort_by_key(|e| e.0);
    let data_at = 12 + 2 + entries.len() * 12 + 4;
    let mut note = b"FUJIFILM".to_vec();
    note.extend(12u32.to_le_bytes());
    note.extend((entries.len() as u16).to_le_bytes());
    let mut extra = Vec::new();
    for (tag, v) in entries {
        note.extend(tag.to_le_bytes());
        match v {
            V::U16(x) => {
                note.extend(3u16.to_le_bytes());
                note.extend(1u32.to_le_bytes());
                note.extend(x.to_le_bytes());
                note.extend([0, 0]);
            }
            V::I32(x) => {
                note.extend(9u16.to_le_bytes());
                note.extend(1u32.to_le_bytes());
                note.extend(x.to_le_bytes());
            }
            V::I32x2(a, b) => {
                note.extend(9u16.to_le_bytes());
                note.extend(2u32.to_le_bytes());
                note.extend(((data_at + extra.len()) as u32).to_le_bytes());
                extra.extend(a.to_le_bytes());
                extra.extend(b.to_le_bytes());
            }
        }
    }
    note.extend(0u32.to_le_bytes());
    note.extend(extra);
    note
}

/// The recipe every full fixture carries.
fn classic_chrome_note() -> Vec<u8> {
    fuji_note(&[
        (0x1001, V::U16(0x84)),      // sharpness +1
        (0x1003, V::U16(0x180)),     // colour −1
        (0x100a, V::I32x2(40, -60)), // WB shift R+2 B−3 (×20)
        (0x100f, V::I32(-2000)),     // clarity −2
        (0x1040, V::I32(32)),        // shadow tone −2
        (0x1041, V::I32(-16)),       // highlight tone +1
        (0x1047, V::I32(64)),        // grain strong
        (0x1048, V::I32(32)),        // colour chrome weak
        (0x104c, V::I32(32)),        // grain large
        (0x104e, V::I32(64)),        // colour chrome FX blue strong
        (0x1401, V::U16(0x600)),     // classic chrome
        (0x1402, V::U16(0x200)),     // DR200
    ])
}

/// A TIFF-structured EXIF block with `make`, a model, a lens and `note` as the MakerNote.
fn exif(order: ByteOrder, make: &str, note: Vec<u8>) -> Vec<u8> {
    let mut ex = IfdBuilder::new();
    ex.set(tags::LENS_MODEL, Value::Ascii("XF23mmF2 R WR".into()));
    ex.set(tags::MAKER_NOTE, Value::Undefined(note));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(tags::MAKE, Value::Ascii(make.into()));
    ifd0.set(tags::MODEL, Value::Ascii("X-T5".into()));
    ifd0.set_child(tags::EXIF_IFD, ex);
    TiffWriter { order, bigtiff: false }.write(&[ifd0]).unwrap()
}

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut s = vec![0xff, marker];
    s.extend(((payload.len() + 2) as u16).to_be_bytes());
    s.extend(payload);
    s
}

/// A JPEG: SOI, APP0, `before` (extra segments), APP1 EXIF, a quantisation table, a scan, EOI.
fn jpeg_with(tiff: &[u8], before: &[Vec<u8>]) -> Vec<u8> {
    let mut j = vec![0xff, 0xd8];
    j.extend(segment(0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
    for s in before {
        j.extend(s);
    }
    j.extend(segment(0xe1, &[b"Exif\0\0".as_slice(), tiff].concat()));
    j.extend(segment(0xdb, &[0u8; 65]));
    j.extend(segment(0xda, &[1, 1, 0, 0, 63, 0]));
    j.extend([0x12, 0x34, 0x56, 0xff, 0x00, 0x78]);
    j.extend([0xff, 0xd9]);
    j
}

fn jpeg(tiff: &[u8]) -> Vec<u8> {
    jpeg_with(tiff, &[])
}

/// A RAF: the 160-byte header with the embedded JPEG's offset and length at 84 / 88, the JPEG, then
/// `raw_len` bytes standing in for the sensor data.
fn raf(jpeg: &[u8], raw_len: usize) -> Vec<u8> {
    let mut out = b"FUJIFILMCCD-RAW 0201FF000000".to_vec();
    let mut model = b"X-T5".to_vec();
    model.resize(32, 0);
    out.extend(model);
    out.resize(160, 0);
    let jpeg_off = 160u32;
    let raw_off = jpeg_off + jpeg.len() as u32;
    for (i, v) in [jpeg_off, jpeg.len() as u32, 0, 0, raw_off, raw_len as u32].iter().enumerate() {
        out[84 + i * 4..88 + i * 4].copy_from_slice(&v.to_be_bytes());
    }
    out.extend(jpeg);
    out.resize(out.len() + raw_len, 0x5a);
    out
}

fn full_jpeg() -> Vec<u8> {
    jpeg(&exif(ByteOrder::Little, "FUJIFILM", classic_chrome_note()))
}

fn full_raf() -> Vec<u8> {
    raf(&full_jpeg(), 4096)
}

/// A file under a per-process temporary folder.
fn temp_file(name: &str, bytes: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lightcraft-fujicraft-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn assert_classic_chrome(r: &FujiRecipe) {
    assert_eq!(r.camera_make.as_deref(), Some("FUJIFILM"));
    assert_eq!(r.camera_model.as_deref(), Some("X-T5"));
    assert_eq!(r.lens_model.as_deref(), Some("XF23mmF2 R WR"));
    assert_eq!(r.film_mode_raw, Some(0x600));
    assert_eq!(r.film_sim, Some(FilmSimId::ClassicChrome));
    assert_eq!(r.mono_filter, None);
    assert_eq!(r.dynamic_range, Some(200));
    assert_eq!(r.highlight_tone, Some(1.0));
    assert_eq!(r.shadow_tone, Some(-2.0));
    assert_eq!(r.saturation_step, Some(-1.0));
    assert_eq!(r.sharpness_step, Some(1));
    assert_eq!(r.clarity_step, Some(-2));
    assert_eq!(r.grain_roughness, Some(GrainLevel::Strong));
    assert_eq!(r.grain_size, Some(GrainSize::Large));
    assert_eq!(r.color_chrome, Some(EffectLevel::Weak));
    assert_eq!(r.color_chrome_fx_blue, Some(EffectLevel::Strong));
    assert_eq!((r.wb_shift_red, r.wb_shift_blue), (Some(2), Some(-3)));
}

// ---------------------------------------------------------------------------------------------------
// MakerNote parsing

#[test]
fn recipe_read_from_jpeg_raf_and_bare_exif_in_both_byte_orders() {
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let tiff = exif(order, "FUJIFILM", classic_chrome_note());
        let j = jpeg(&tiff);
        assert_classic_chrome(&inspect_bytes(&j).unwrap());
        assert_classic_chrome(&inspect_bytes(&raf(&j, 2048)).unwrap());
        assert_classic_chrome(&inspect_bytes(&tiff).unwrap());
        assert_classic_chrome(&inspect_bytes(&[b"Exif\0\0".as_slice(), &tiff].concat()).unwrap());
    }
}

#[test]
fn files_are_read_sparsely_and_agree_with_bytes() {
    let raf_path = temp_file("full.raf", &full_raf());
    let jpg_path = temp_file("full.jpg", &full_jpeg());
    assert_classic_chrome(&inspect_file(&raf_path).unwrap());
    assert_classic_chrome(&inspect_file(&jpg_path).unwrap());

    // a RAF cut short after its embedded JPEG's EXIF still yields the recipe (the sensor data is never needed)
    let whole = full_raf();
    // (the JPEG ends with 87 bytes of tables, scan and EOI after its EXIF segment)
    let cut = whole.len() - 4096 - 80;
    assert_classic_chrome(&inspect_file(&temp_file("cut.raf", &whole[..cut])).unwrap());

    // EXIF placed beyond the read cap: found in memory, not by the bounded file read
    let filler: Vec<Vec<u8>> = (0..(MAX_METADATA_BYTES / 65_000 + 2)).map(|_| segment(0xe2, &vec![0u8; 65_000])).collect();
    let far = raf(&jpeg_with(&exif(ByteOrder::Little, "FUJIFILM", classic_chrome_note()), &filler), 16);
    assert_classic_chrome(&inspect_bytes(&far).unwrap());
    let far_path = temp_file("far.raf", &far);
    assert_eq!(inspect_file(&far_path), Err(FujiError::NoExif));
    let _ = std::fs::remove_file(far_path);

    let missing = raf_path.with_file_name("does-not-exist.raf");
    assert!(matches!(inspect_file(&missing), Err(FujiError::Io { .. })));
}

#[test]
fn monochrome_codes_override_film_mode() {
    let cases = [
        (0x300, FilmSimId::Monochrome, None),
        (0x301, FilmSimId::Monochrome, Some(MonoFilter::Red)),
        (0x302, FilmSimId::Monochrome, Some(MonoFilter::Yellow)),
        (0x303, FilmSimId::Monochrome, Some(MonoFilter::Green)),
        (0x310, FilmSimId::Monochrome, Some(MonoFilter::Sepia)),
        (0x500, FilmSimId::Acros, None),
        (0x501, FilmSimId::AcrosR, Some(MonoFilter::Red)),
        (0x502, FilmSimId::AcrosY, Some(MonoFilter::Yellow)),
        (0x503, FilmSimId::AcrosG, Some(MonoFilter::Green)),
    ];
    for (code, sim, filter) in cases {
        let note = fuji_note(&[(0x1003, V::U16(code)), (0x1401, V::U16(0x000))]);
        let r = inspect_bytes(&jpeg(&exif(ByteOrder::Little, "FUJIFILM", note))).unwrap();
        assert_eq!((r.film_sim, r.mono_filter, r.saturation_step), (Some(sim), filter, None), "code {code:#x}");
    }
}

#[test]
fn film_modes_dynamic_range_and_tone_encodings() {
    let read = |entries: &[(u16, V)]| inspect_bytes(&exif(ByteOrder::Little, "FUJIFILM", fuji_note(entries))).unwrap();
    let modes = [
        (0x000, Some(FilmSimId::Provia)),
        (0x120, Some(FilmSimId::Astia)),
        (0x200, Some(FilmSimId::Velvia)),
        (0x400, Some(FilmSimId::Velvia)),
        (0x500, Some(FilmSimId::ProNegStd)),
        (0x501, Some(FilmSimId::ProNegHi)),
        (0x600, Some(FilmSimId::ClassicChrome)),
        (0x700, Some(FilmSimId::Eterna)),
        (0x800, Some(FilmSimId::ClassicNeg)),
        (0x900, Some(FilmSimId::EternaBleachBypass)),
        (0xa00, Some(FilmSimId::NostalgicNeg)),
        (0xb00, Some(FilmSimId::RealaAce)),
        (0x100, None),
        (0x1234, None),
    ];
    for (code, sim) in modes {
        let r = read(&[(0x1401, V::U16(code))]);
        assert_eq!((r.film_mode_raw, r.film_sim), (Some(code), sim), "film mode {code:#x}");
    }
    for (setting, manual, dr) in [(0x100, None, Some(100)), (0x201, None, Some(400)), (0x1, Some(400), Some(400)), (0x0, Some(400), None)] {
        let mut e = vec![(0x1402, V::U16(setting))];
        if let Some(m) = manual {
            e.push((0x1403, V::U16(m)));
        }
        assert_eq!(read(&e).dynamic_range, dr, "DR setting {setting:#x}");
    }
    // −64..+64 in 8ths of 16: stored −64 is +4, +32 is −2, half steps allowed, off-grid unknown
    for (stored, steps) in [(-64, Some(4.0)), (-8, Some(0.5)), (0, Some(0.0)), (24, Some(-1.5)), (32, Some(-2.0)), (5, None), (-128, None)] {
        let r = read(&[(0x1040, V::I32(stored)), (0x1041, V::I32(stored))]);
        assert_eq!((r.shadow_tone, r.highlight_tone), (steps, steps), "tone {stored}");
    }
    // older cameras store the WB shift unscaled
    let r = read(&[(0x100a, V::I32x2(3, -4))]);
    assert_eq!((r.wb_shift_red, r.wb_shift_blue), (Some(3), Some(-4)));
}

#[test]
fn other_makes_and_missing_exif_are_errors() {
    let canon = exif(ByteOrder::Little, "Canon", vec![1, 0, 1, 0, 3, 0, 1, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(inspect_bytes(&jpeg(&canon)), Err(FujiError::NotFujifilm { make: Some("Canon".into()) }));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(tags::MAKE, Value::Ascii("FUJIFILM".into()));
    let bare = TiffWriter { order: ByteOrder::Little, bigtiff: false }.write(&[ifd0]).unwrap();
    assert!(matches!(inspect_bytes(&bare), Err(FujiError::NotFujifilm { .. })));
    let no_exif = [vec![0xff, 0xd8], segment(0xe0, b"JFIF\0"), vec![0xff, 0xda, 0, 2, 0xff, 0xd9]].concat();
    assert_eq!(inspect_bytes(&no_exif), Err(FujiError::NoExif));
    assert_eq!(inspect_bytes(b"GIF89a"), Err(FujiError::UnsupportedFormat));
    assert_eq!(inspect_bytes(&[]), Err(FujiError::UnsupportedFormat));
}

// ---------------------------------------------------------------------------------------------------
// Hostile-input sweep: nothing may panic

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

#[test]
fn hostile_input_sweep() {
    let j = full_jpeg();
    let r = full_raf();
    // every truncation
    for src in [&j, &r] {
        for n in 0..=src.len() {
            let _ = inspect_bytes(&src[..n]);
        }
    }
    // single-byte corruptions everywhere in the JPEG, and over the RAF header + start of its JPEG
    for (src, upto) in [(&j, j.len()), (&r, 400.min(r.len()))] {
        for i in 0..upto {
            for x in [0xff, 0x80, 0x01, 0x7f] {
                let mut m = src.clone();
                m[i] ^= x;
                let _ = inspect_bytes(&m);
            }
        }
    }
    // random bodies behind each recognised signature
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    let heads: [&[u8]; 6] = [b"", b"FUJIFILMCCD-RAW", &[0xff, 0xd8], b"II*\0", b"MM\0*", b"Exif\0\0II*\0"];
    for round in 0..3000 {
        let head = heads[round % heads.len()];
        let len = (rng.next() % 700) as usize;
        let _ = inspect_bytes(&[head, &rng.bytes(len)].concat());
    }
    // hand-made hostile structures
    let mut huge = full_raf();
    huge[84..88].copy_from_slice(&u32::MAX.to_be_bytes());
    huge[88..92].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(inspect_bytes(&huge).is_err());
    let mut past_end = full_raf();
    past_end[88..92].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_classic_chrome(&inspect_bytes(&past_end).unwrap());
    let mut note = classic_chrome_note();
    note[8..12].copy_from_slice(&u32::MAX.to_le_bytes()); // IFD offset outside the note
    assert!(inspect_bytes(&jpeg(&exif(ByteOrder::Little, "FUJIFILM", note))).is_err());
    let mut note = classic_chrome_note();
    note[12..14].copy_from_slice(&u16::MAX.to_le_bytes()); // entry count far past the data
    let _ = inspect_bytes(&jpeg(&exif(ByteOrder::Little, "FUJIFILM", note)));
    for bad_len in [0u16, 1] {
        let mut b = vec![0xff, 0xd8, 0xff, 0xe1];
        b.extend(bad_len.to_be_bytes());
        b.extend(b"Exif\0\0II*\0");
        assert!(inspect_bytes(&b).is_err());
    }
    // the bounded file reader on damaged files
    for n in [0, 10, 90, 100, 300, r.len() / 2] {
        let _ = inspect_file(&temp_file(&format!("trunc-{n}.raf"), &r[..n]));
    }
    let _ = inspect_file(&temp_file("huge.raf", &huge));
}

// ---------------------------------------------------------------------------------------------------
// Film looks

fn at(l: &Lut3d, r: usize, g: usize, b: usize) -> [f32; 3] {
    l.data[r + l.size * (g + l.size * b)]
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn spread(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

#[test]
fn every_lut_is_bounded_monotonic_on_grey_and_matches_its_kind() {
    for sim in FilmSimId::ALL {
        let l = sim.generate_lut();
        assert_eq!((l.size, l.data.len()), (LUT_SIZE, LUT_SIZE.pow(3)), "{sim:?}");
        assert!(l.data.iter().flatten().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{sim:?} out of range");
        let grey: Vec<f32> = (0..LUT_SIZE).map(|i| luma(at(&l, i, i, i))).collect();
        assert!(grey.windows(2).all(|w| w[1] >= w[0] - 1e-4), "{sim:?} grey ramp not monotonic: {grey:?}");
        assert!(grey[LUT_SIZE - 1] - grey[0] > 0.8, "{sim:?} lost its tonal range");
        let max_spread = l.data.iter().map(|c| spread(*c)).fold(0.0f32, f32::max);
        if sim.is_monochrome() {
            assert!(max_spread < 1e-6, "{sim:?} is not neutral");
        } else {
            assert!(max_spread > 0.3, "{sim:?} lost its colour");
        }
        assert_eq!(l, sim.generate_lut(), "{sim:?} not deterministic");
    }
}

#[test]
fn luts_are_pairwise_distinct() {
    let luts: Vec<(FilmSimId, Lut3d)> = FilmSimId::ALL.iter().map(|s| (*s, s.generate_lut())).collect();
    for (i, (a, la)) in luts.iter().enumerate() {
        for (b, lb) in &luts[i + 1..] {
            let diff: f32 =
                la.data.iter().zip(&lb.data).map(|(x, y)| (0..3).map(|k| (x[k] - y[k]).abs()).sum::<f32>()).sum::<f32>() / (la.data.len() * 3) as f32;
            assert!(diff > 0.004, "{a:?} and {b:?} look the same (mean difference {diff})");
        }
    }
}

#[test]
fn looks_keep_their_character() {
    let lut = |s: FilmSimId| s.generate_lut();
    // mean colourfulness over moderately saturated inputs
    let colourful = |l: &Lut3d| {
        let samples = [(12, 5, 4), (4, 12, 5), (4, 6, 12), (12, 12, 4), (4, 11, 11), (11, 4, 11), (10, 7, 5), (6, 9, 6)];
        samples.iter().map(|&(r, g, b)| spread(at(l, r, g, b))).sum::<f32>()
    };
    let (velvia, provia, chrome, eterna, bypass) = (
        colourful(&lut(FilmSimId::Velvia)),
        colourful(&lut(FilmSimId::Provia)),
        colourful(&lut(FilmSimId::ClassicChrome)),
        colourful(&lut(FilmSimId::Eterna)),
        colourful(&lut(FilmSimId::EternaBleachBypass)),
    );
    assert!(velvia > provia && provia > eterna && eterna > bypass, "{velvia} {provia} {eterna} {bypass}");
    assert!(chrome < provia, "{chrome} {provia}");
    // midtone contrast: bleach bypass > provia > eterna; eterna lifts its blacks
    let slope = |l: &Lut3d| luma(at(l, 12, 12, 12)) - luma(at(l, 4, 4, 4));
    let (p, e, b) = (lut(FilmSimId::Provia), lut(FilmSimId::Eterna), lut(FilmSimId::EternaBleachBypass));
    assert!(slope(&b) > slope(&p) && slope(&p) > slope(&e));
    assert!(luma(at(&e, 0, 0, 0)) > luma(at(&p, 0, 0, 0)));
    // colour filters: red lightens reds and darkens blue skies against unfiltered ACROS; green lightens foliage
    let (acros, red, green) = (lut(FilmSimId::Acros), lut(FilmSimId::AcrosR), lut(FilmSimId::AcrosG));
    let (pure_red, sky, foliage) = ((16, 2, 2), (4, 8, 16), (5, 14, 3));
    let v = |l: &Lut3d, c: (usize, usize, usize)| at(l, c.0, c.1, c.2)[0];
    assert!(v(&red, pure_red) > v(&acros, pure_red));
    assert!(v(&red, sky) < v(&acros, sky));
    assert!(v(&green, foliage) > v(&red, foliage));
}

#[test]
fn catalog_keys_and_profile_ids_resolve() {
    for sim in FilmSimId::ALL {
        assert_eq!(sim.spec().id, sim);
        let json = serde_json::to_value(sim).unwrap();
        assert_eq!(json.as_str(), Some(sim.key()));
        assert_eq!(serde_json::from_value::<FilmSimId>(json).unwrap(), sim);
        for text in [sim.key().to_string(), sim.key().replace('_', "-").to_uppercase(), sim.lut_profile_id().to_string()] {
            assert_eq!(FilmSimId::from_key(&text), Some(sim), "{text}");
        }
        assert!(lut::is_lut_profile(sim.lut_profile_id()));
    }
    assert_eq!(CATALOG.len(), FilmSimId::ALL.len());
    assert_eq!(FilmSimId::from_key("kodachrome"), None);
}

#[test]
fn registration_is_idempotent_and_self_healing() {
    assert_eq!(register_all_luts(), 16);
    assert_eq!(register_all_luts(), 16);
    for sim in FilmSimId::ALL {
        assert_eq!(lut::get(sim.lut_profile_id()).as_deref(), Some(&sim.generate_lut()), "{sim:?}");
    }
    let id = FilmSimId::Velvia.lut_profile_id();
    lut::register(id, Lut3d { size: 2, data: vec![[0.5; 3]; 8], domain_min: [0.0; 3], domain_max: [1.0; 3], title: None });
    register_all_luts();
    assert_eq!(lut::get(id).as_deref(), Some(&FilmSimId::Velvia.generate_lut()));
}

#[test]
fn applying_a_look_sets_profile_amount_and_treatment() {
    let mut s = DevelopSettings::default();
    FilmSimId::ClassicChrome.apply_to_settings(&mut s, 250.0);
    assert_eq!((s.profile.id.as_str(), s.profile.amount, s.treatment), ("lut:fuji-classic-chrome", 200.0, Treatment::Color));
    FilmSimId::Velvia.apply_to_settings(&mut s, -5.0);
    assert_eq!(s.profile.amount, 0.0);
    FilmSimId::Velvia.apply_to_settings(&mut s, f32::NAN);
    assert!((0.0..=200.0).contains(&s.profile.amount));

    FilmSimId::AcrosR.apply_to_settings(&mut s, 100.0);
    assert_eq!(s.treatment, Treatment::Bw);
    assert!(s.bw_mix.red > 0.0 && s.bw_mix.blue < 0.0);
    assert!(s.grain.amount > 0.0, "ACROS adds a fine grain to a photo without one");
    FilmSimId::Provia.apply_to_settings(&mut s, 100.0);
    assert_eq!(s.treatment, Treatment::Color);

    let mut grainy = DevelopSettings::default();
    grainy.grain.amount = 70.0;
    FilmSimId::Acros.apply_to_settings(&mut grainy, 100.0);
    assert_eq!(grainy.grain.amount, 70.0, "an existing grain is kept");
}

// ---------------------------------------------------------------------------------------------------
// Recipe matching

fn assert_in_range(s: &DevelopSettings) {
    for c in CONTROLS {
        let v = controls::get(s, c.id).unwrap();
        assert!(v.is_finite() && v >= c.min && v <= c.max, "{} = {v} outside {}..{}", c.id, c.min, c.max);
    }
}

#[test]
fn in_camera_recipe_maps_onto_develop_controls() {
    let recipe = inspect_bytes(&full_jpeg()).unwrap();
    let before = DevelopSettings::for_raw(5500.0, 0.0);
    let mut s = before.clone();
    let p = apply_in_camera_recipe(&recipe, &mut s);
    assert_eq!((p.film_sim, p.film_sim_detected, p.profile_id.as_str()), (FilmSimId::ClassicChrome, true, "lut:fuji-classic-chrome"));
    assert_eq!(s.profile.id, p.profile_id);
    assert_in_range(&s);
    for c in &p.changes {
        assert_eq!(controls::get(&s, &c.control), Some(c.value), "{} not as reported", c.control);
        assert!(!c.reason.is_empty());
    }
    assert!(s.light.shadows > 0.0, "shadow tone −2 lifts the shadows");
    assert!(s.effects.clarity < 0.0, "clarity −2 softens");
    assert!(s.color.saturation < 0.0, "colour −1 desaturates");
    assert!(s.grain.amount > 0.0);
    assert!(s.mixer.red.lum < 0.0, "colour chrome deepens reds");
    assert!(s.mixer.blue.lum < s.mixer.aqua.lum && s.mixer.aqua.lum < 0.0, "FX blue deepens blues most");
    assert!(s.wb.temp > before.wb.temp, "R+2 B−3 warms");
    assert!(s.detail.sharpen_amount > before.detail.sharpen_amount, "sharpness +1");
    assert!(p.explanation.contains("Classic Chrome"));

    // relations between recipes
    let with = |f: &dyn Fn(&mut FujiRecipe)| {
        let mut r = recipe.clone();
        f(&mut r);
        let mut s = DevelopSettings::default();
        apply_in_camera_recipe(&r, &mut s);
        s
    };
    assert!(with(&|r| r.highlight_tone = Some(2.0)).light.highlights > with(&|r| r.highlight_tone = Some(-1.0)).light.highlights);
    assert!(with(&|r| r.dynamic_range = Some(400)).light.highlights < with(&|r| r.dynamic_range = Some(100)).light.highlights);
    assert!(with(&|r| r.grain_size = Some(GrainSize::Large)).grain.size > with(&|r| r.grain_size = Some(GrainSize::Small)).grain.size);
    assert_eq!(with(&|r| r.grain_roughness = Some(GrainLevel::Off)).grain.amount, 0.0);
}

#[test]
fn recipe_matching_is_deterministic_and_stays_in_range_at_extremes() {
    let recipe = inspect_bytes(&full_jpeg()).unwrap();
    let (mut a, mut b) = (DevelopSettings::default(), DevelopSettings::default());
    assert_eq!(apply_in_camera_recipe(&recipe, &mut a), apply_in_camera_recipe(&recipe, &mut b));
    assert_eq!(a, b);

    let extreme = FujiRecipe {
        film_sim: Some(FilmSimId::Velvia),
        dynamic_range: Some(400),
        highlight_tone: Some(4.0),
        shadow_tone: Some(4.0),
        saturation_step: Some(4.0),
        sharpness_step: Some(4),
        clarity_step: Some(5),
        grain_roughness: Some(GrainLevel::Strong),
        grain_size: Some(GrainSize::Large),
        color_chrome: Some(EffectLevel::Strong),
        color_chrome_fx_blue: Some(EffectLevel::Strong),
        wb_shift_red: Some(9),
        wb_shift_blue: Some(-9),
        ..FujiRecipe::default()
    };
    for temp in [2000.0, 6500.0, 50000.0] {
        let mut s = DevelopSettings::for_raw(temp, 150.0);
        apply_in_camera_recipe(&extreme, &mut s);
        assert_in_range(&s);
    }
}

#[test]
fn missing_or_unreproducible_settings_are_reported() {
    let mut s = DevelopSettings::default();
    let p = apply_in_camera_recipe(&FujiRecipe::default(), &mut s);
    assert_eq!((p.film_sim, p.film_sim_detected), (FilmSimId::Provia, false));
    assert!(!p.not_matched.is_empty(), "the default look must be reported as a default");

    let sepia = FujiRecipe {
        film_sim: Some(FilmSimId::Monochrome),
        mono_filter: Some(MonoFilter::Sepia),
        color_chrome: Some(EffectLevel::Strong),
        ..FujiRecipe::default()
    };
    let p = apply_in_camera_recipe(&sepia, &mut s);
    assert_eq!(p.treatment, Treatment::Bw);
    assert!(p.not_matched.iter().any(|n| n.contains("Sepia")));
    assert!(p.not_matched.iter().any(|n| n.contains("chrome")));

    let red = FujiRecipe { film_sim: Some(FilmSimId::Monochrome), mono_filter: Some(MonoFilter::Red), ..FujiRecipe::default() };
    let mut s = DevelopSettings::default();
    apply_in_camera_recipe(&red, &mut s);
    assert!(s.bw_mix.red > 0.0 && s.bw_mix.blue < 0.0, "Monochrome + R uses the red filter mix");
}

// ---------------------------------------------------------------------------------------------------
// Adapter and registry

struct StubAdapter;

impl CameraVendorAdapter for StubAdapter {
    fn id(&self) -> &'static str {
        "org.example.ricohcraft"
    }
    fn name(&self) -> &'static str {
        "Stub"
    }
    fn vendor(&self) -> &'static str {
        "RICOH"
    }
    fn matches_make(&self, make: &str) -> bool {
        make.to_ascii_uppercase().starts_with("RICOH")
    }
    fn register_looks(&self) -> usize {
        1
    }
    fn list_looks(&self) -> Vec<LookSummary> {
        vec![LookSummary {
            adapter: self.id().into(),
            key: "positive".into(),
            name: "Positive".into(),
            description: String::new(),
            profile_id: "lut:stub-positive".into(),
            monochrome: false,
        }]
    }
    fn inspect_file_json(&self, _: &Path) -> Result<serde_json::Value, FujiError> {
        Err(FujiError::UnsupportedFormat)
    }
    fn match_file_into_settings(&self, _: &Path, _: &mut DevelopSettings) -> Result<RecipePatch, FujiError> {
        Err(FujiError::UnsupportedFormat)
    }
}

#[test]
fn fujicraft_adapter_recognises_makes_and_lists_looks() {
    let a = FujiCraftAdapter;
    for make in ["FUJIFILM", "Fujifilm", " FUJI PHOTO FILM CO., LTD. ", "FUJI"] {
        assert!(a.matches_make(make), "{make}");
    }
    for make in ["SONY", "NIKON CORPORATION", "Canon", "FUJITSU", ""] {
        assert!(!a.matches_make(make), "{make}");
    }
    let looks = a.list_looks();
    assert_eq!(looks.len(), a.register_looks());
    let mut ids: Vec<&str> = looks.iter().map(|l| l.profile_id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), looks.len(), "profile ids are unique");
    assert!(looks.iter().all(|l| FilmSimId::from_key(&l.key).is_some_and(|s| s.lut_profile_id() == l.profile_id)));
}

#[test]
fn adapter_reads_and_matches_files() {
    let a = FujiCraftAdapter;
    let path = temp_file("adapter.raf", &full_raf());
    let json = a.inspect_file_json(&path).unwrap();
    assert_eq!(json["adapter"], "io.github.il-figlio.fujicraft");
    assert_eq!(json["recipe"]["film_sim"], "classic_chrome");
    assert_eq!(json["look"]["profile_id"], "lut:fuji-classic-chrome");
    let mut s = DevelopSettings::default();
    let p = a.match_file_into_settings(&path, &mut s).unwrap();
    assert_eq!((p.film_sim, s.profile.id.as_str()), (FilmSimId::ClassicChrome, "lut:fuji-classic-chrome"));
    let canon = temp_file("canon.jpg", &jpeg(&exif(ByteOrder::Little, "Canon", vec![0; 16])));
    let before = s.clone();
    assert!(matches!(a.match_file_into_settings(&canon, &mut s), Err(FujiError::NotFujifilm { .. })));
    assert_eq!(s, before, "a failed match leaves the settings alone");
}

#[test]
fn registry_holds_several_vendors() {
    let mut reg = AdapterRegistry::with_builtin();
    assert_eq!(reg.len(), 1);
    assert!(matches!(reg.register(Box::new(FujiCraftAdapter)), Err(FujiError::DuplicateAdapter(_))));
    reg.register(Box::new(StubAdapter)).unwrap();
    assert_eq!(reg.for_make("FUJIFILM").map(|a| a.id()), Some("io.github.il-figlio.fujicraft"));
    assert_eq!(reg.for_make("RICOH IMAGING COMPANY, LTD.").map(|a| a.id()), Some("org.example.ricohcraft"));
    assert!(reg.for_make("Canon").is_none());
    assert_eq!(reg.get("org.example.ricohcraft").map(|a| a.vendor()), Some("RICOH"));
    assert_eq!(reg.register_all_looks(), 17);
    let looks = reg.list_looks();
    assert_eq!(looks.len(), 17);
    assert!(looks.iter().any(|l| l.adapter == "org.example.ricohcraft"));
    assert!(AdapterRegistry::new().is_empty());
}
