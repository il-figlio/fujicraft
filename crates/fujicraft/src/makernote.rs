//! The Fujifilm in-camera recipe, read from the MakerNote of a RAF, a JPEG or a TIFF-structured EXIF block.
//!
//! Containers: a RAF starts with `FUJIFILMCCD-RAW`; bytes 84..88 and 88..92 (big-endian `u32`) give the
//! offset and length of the embedded JPEG, whose APP1 `Exif\0\0` segment holds the TIFF-structured EXIF.
//! IFD0 gives `Make` / `Model` and the Exif IFD pointer; the Exif IFD gives `LensModel` and `MakerNote`.
//! The Fujifilm note is `FUJIFILM`, a little-endian `u32` IFD offset, then a little-endian IFD whose
//! offsets are relative to the start of the note. IFD walking is `craft_tiff`'s bounded reader.
//!
//! Tag numbers and value meanings follow the public tag documentation for Fujifilm maker notes (the same
//! source `craft_metadata::fuji` names); no third-party code was consulted.
//!
//! Every read is bounded: [`inspect_file`] reads the RAF header and at most [`MAX_METADATA_BYTES`] of the
//! embedded JPEG (never the sensor data), and nothing here panics on damaged, truncated or hostile input.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use craft_tiff::makernote::{MakerNoteKind, parse_makernote};
use craft_tiff::{Ifd, ParseOptions, Tiff, tags};
use serde::{Deserialize, Serialize};

use crate::FujiError;
use crate::sims::FilmSimId;

/// The most bytes [`inspect_file`] reads past a RAF header: the EXIF segment sits at the start of the
/// embedded JPEG and a JPEG segment is at most 64 KiB, so this is generous.
pub const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;

const RAF_MAGIC: &[u8] = b"FUJIFILMCCD-RAW";
/// The RAF header up to and including the embedded JPEG's offset and length.
const RAF_HEADER_BYTES: usize = 92;
/// JPEG segments scanned before giving up on finding EXIF.
const MAX_JPEG_SEGMENTS: usize = 1024;
/// Longest camera / lens string kept.
const MAX_TEXT: usize = 256;

// MakerNote tags.
const SHARPNESS: u16 = 0x1001;
const SATURATION: u16 = 0x1003;
const WB_FINE_TUNE: u16 = 0x100a;
const CLARITY: u16 = 0x100f;
const SHADOW_TONE: u16 = 0x1040;
const HIGHLIGHT_TONE: u16 = 0x1041;
const GRAIN_ROUGHNESS: u16 = 0x1047;
const COLOR_CHROME: u16 = 0x1048;
const GRAIN_SIZE: u16 = 0x104c;
const COLOR_CHROME_FX_BLUE: u16 = 0x104e;
const FILM_MODE: u16 = 0x1401;
const DYNAMIC_RANGE_SETTING: u16 = 0x1402;
const DEVELOPMENT_DYNAMIC_RANGE: u16 = 0x1403;

/// Grain effect roughness (`0x1047`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrainLevel {
    Off,
    Weak,
    Strong,
}

/// Grain effect size (`0x104C`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrainSize {
    Small,
    Large,
}

/// Strength of the colour chrome effects (`0x1048`, `0x104E`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectLevel {
    Off,
    Weak,
    Strong,
}

/// The colour filter of a monochrome film simulation (`0x1003`), or sepia toning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonoFilter {
    Red,
    Yellow,
    Green,
    Sepia,
}

/// The settings recovered from a Fujifilm file. `None` means the file does not record that setting (or
/// records a value this reader does not know).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FujiRecipe {
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    /// The raw `FilmMode` (`0x1401`) code.
    pub film_mode_raw: Option<u16>,
    /// The film simulation: from `0x1003` for the monochrome ones, else from `FilmMode`.
    pub film_sim: Option<FilmSimId>,
    /// The filter (or sepia) of a monochrome film simulation.
    pub mono_filter: Option<MonoFilter>,
    /// Dynamic range in percent: 100, 200 or 400 (`0x1402`, with `0x1403` when set manually).
    pub dynamic_range: Option<u16>,
    /// Highlight tone in camera steps, −2..+4 (positive: harder highlights).
    pub highlight_tone: Option<f32>,
    /// Shadow tone in camera steps, −2..+4 (positive: deeper shadows).
    pub shadow_tone: Option<f32>,
    /// Colour (saturation) step, −4..+4; absent for monochrome film simulations.
    pub saturation_step: Option<f32>,
    /// Sharpness step, −4..+4.
    pub sharpness_step: Option<i16>,
    /// Clarity step, −5..+5.
    pub clarity_step: Option<i16>,
    pub grain_roughness: Option<GrainLevel>,
    pub grain_size: Option<GrainSize>,
    pub color_chrome: Option<EffectLevel>,
    pub color_chrome_fx_blue: Option<EffectLevel>,
    /// White balance shift on the camera's red axis, −9..+9.
    pub wb_shift_red: Option<i16>,
    /// White balance shift on the camera's blue axis, −9..+9.
    pub wb_shift_blue: Option<i16>,
}

/// The recipe in a RAF, JPEG or TIFF-structured EXIF block (with or without the `Exif\0\0` prefix) held in
/// memory. A RAF may be cut short after its embedded JPEG's EXIF segment.
pub fn inspect_bytes(bytes: &[u8]) -> Result<FujiRecipe, FujiError> {
    if bytes.starts_with(RAF_MAGIC) {
        return recipe_from_jpeg(raf_embedded_jpeg(bytes)?);
    }
    if is_jpeg(bytes) {
        return recipe_from_jpeg(bytes);
    }
    if let Some(tiff) = bytes.strip_prefix(b"Exif\0\0") {
        return recipe_from_tiff(tiff);
    }
    if is_tiff(bytes) {
        return recipe_from_tiff(bytes);
    }
    Err(FujiError::UnsupportedFormat)
}

/// The recipe in the file at `path`, read sparsely: a RAF contributes its header and at most
/// [`MAX_METADATA_BYTES`] from the start of its embedded JPEG; a JPEG or TIFF at most its first
/// [`MAX_METADATA_BYTES`].
pub fn inspect_file(path: &Path) -> Result<FujiRecipe, FujiError> {
    let io = |e: std::io::Error| FujiError::Io { path: path.display().to_string(), message: e.to_string() };
    let mut file = File::open(path).map_err(io)?;
    let mut head = Vec::with_capacity(RAF_HEADER_BYTES);
    (&mut file).take(RAF_HEADER_BYTES as u64).read_to_end(&mut head).map_err(io)?;
    if head.starts_with(RAF_MAGIC) {
        let (off, len) = raf_jpeg_span(&head)?;
        file.seek(SeekFrom::Start(off as u64)).map_err(io)?;
        let mut jpeg = Vec::new();
        file.take(len.min(MAX_METADATA_BYTES) as u64).read_to_end(&mut jpeg).map_err(io)?;
        if jpeg.is_empty() {
            return Err(FujiError::Malformed("the RAF's embedded JPEG lies outside the file"));
        }
        return recipe_from_jpeg(&jpeg);
    }
    let more = MAX_METADATA_BYTES.saturating_sub(head.len()) as u64;
    file.take(more).read_to_end(&mut head).map_err(io)?;
    inspect_bytes(&head)
}

fn is_jpeg(b: &[u8]) -> bool {
    b.starts_with(&[0xff, 0xd8])
}

fn is_tiff(b: &[u8]) -> bool {
    b.starts_with(b"II*\0") || b.starts_with(b"MM\0*")
}

fn be_u32(b: &[u8], at: usize) -> Option<usize> {
    let bytes: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(bytes)).ok()
}

/// Offset and length of a RAF's embedded JPEG, from its header.
fn raf_jpeg_span(head: &[u8]) -> Result<(usize, usize), FujiError> {
    let truncated = FujiError::Malformed("truncated RAF header");
    let off = be_u32(head, 84).ok_or(truncated.clone())?;
    let len = be_u32(head, 88).ok_or(truncated)?;
    if off < RAF_HEADER_BYTES || len == 0 {
        return Err(FujiError::Malformed("the RAF has no embedded JPEG"));
    }
    Ok((off, len))
}

/// The embedded JPEG of a RAF in memory; cut at the end of the buffer when the file was truncated (the
/// EXIF segment is at the JPEG's start).
fn raf_embedded_jpeg(bytes: &[u8]) -> Result<&[u8], FujiError> {
    let (off, len) = raf_jpeg_span(bytes)?;
    let end = off.checked_add(len).ok_or(FujiError::Malformed("the RAF's embedded JPEG length overflows"))?.min(bytes.len());
    bytes.get(off..end).filter(|j| !j.is_empty()).ok_or(FujiError::Malformed("the RAF's embedded JPEG lies outside the file"))
}

fn recipe_from_jpeg(jpeg: &[u8]) -> Result<FujiRecipe, FujiError> {
    if !is_jpeg(jpeg) {
        return Err(FujiError::Malformed("the embedded preview is not a JPEG"));
    }
    recipe_from_tiff(jpeg_exif(jpeg).ok_or(FujiError::NoExif)?)
}

/// The TIFF-structured payload of the first APP1 `Exif\0\0` segment, before the image data. A segment that
/// runs past the buffer is cut at its end.
fn jpeg_exif(jpeg: &[u8]) -> Option<&[u8]> {
    let mut at = 2usize;
    for _ in 0..MAX_JPEG_SEGMENTS {
        if *jpeg.get(at)? != 0xff {
            return None;
        }
        let marker = *jpeg.get(at.checked_add(1)?)?;
        match marker {
            // fill byte
            0xff => at = at.checked_add(1)?,
            // markers without a length
            0x01 | 0xd0..=0xd8 => at = at.checked_add(2)?,
            // start of scan or end of image: EXIF comes before both
            0xd9 | 0xda => return None,
            _ => {
                let len_at = at.checked_add(2)?;
                let len = usize::from(u16::from_be_bytes([*jpeg.get(len_at)?, *jpeg.get(len_at.checked_add(1)?)?]));
                if len < 2 {
                    return None;
                }
                let start = len_at.checked_add(2)?;
                let end = len_at.checked_add(len)?;
                if marker == 0xe1 {
                    let payload = jpeg.get(start..end.min(jpeg.len()))?;
                    if let Some(tiff) = payload.strip_prefix(b"Exif\0\0") {
                        return Some(tiff);
                    }
                }
                at = end;
            }
        }
    }
    None
}

fn recipe_from_tiff(data: &[u8]) -> Result<FujiRecipe, FujiError> {
    // EXIF needs IFD0, the Exif IFD and maybe the interop / GPS IFDs: tight limits, whatever the input size
    let opts = ParseOptions { max_ifds: 32, max_depth: 4, value_budget: Some(8 << 20), ..Default::default() };
    let tiff = Tiff::parse_with(data, &opts).map_err(|_| FujiError::Malformed("unreadable EXIF block"))?;
    let ifd0 = tiff.ifds.first().ok_or(FujiError::NoExif)?;
    let make = text(ifd0, tags::MAKE);
    let exif = ifd0.exif.as_deref();
    let not_fuji = || FujiError::NotFujifilm { make: make.clone() };
    let entry = exif.and_then(|e| e.get(tags::MAKER_NOTE)).ok_or_else(not_fuji)?;
    let len = u64::try_from(entry.count()).map_err(|_| not_fuji())?;
    let note = parse_makernote(data, entry.offset, len, tiff.order, make.as_deref().unwrap_or_default())
        .filter(|n| n.kind == MakerNoteKind::Fujifilm)
        .ok_or_else(not_fuji)?;
    let mut recipe = decode(&note.ifd);
    recipe.camera_model = text(ifd0, tags::MODEL);
    recipe.lens_model = exif.and_then(|e| text(e, tags::LENS_MODEL));
    recipe.camera_make = make;
    Ok(recipe)
}

/// A text tag, trimmed; `None` when empty.
fn text(ifd: &Ifd, tag: u16) -> Option<String> {
    let s = ifd.string(tag)?;
    let s: String = s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).chars().take(MAX_TEXT).collect();
    (!s.is_empty()).then_some(s)
}

/// The recipe fields of a Fujifilm MakerNote IFD.
fn decode(ifd: &Ifd) -> FujiRecipe {
    let film_mode_raw = ifd.u16(FILM_MODE);
    let color = ifd.u16(SATURATION);
    let mono = color.and_then(mono_code);
    let film_sim = match mono {
        Some((sim, _)) => Some(sim),
        None => film_mode_raw.and_then(film_mode_sim),
    };
    let (wb_shift_red, wb_shift_blue) = wb_shift(ifd).unzip();
    FujiRecipe {
        film_mode_raw,
        film_sim,
        mono_filter: mono.and_then(|(_, f)| f),
        dynamic_range: dynamic_range(ifd),
        highlight_tone: ifd.i64(HIGHLIGHT_TONE).and_then(tone_steps),
        shadow_tone: ifd.i64(SHADOW_TONE).and_then(tone_steps),
        saturation_step: if mono.is_some() { None } else { color.and_then(color_step) },
        sharpness_step: ifd.u16(SHARPNESS).and_then(sharpness_step),
        clarity_step: ifd.i64(CLARITY).and_then(clarity_step),
        grain_roughness: ifd.i64(GRAIN_ROUGHNESS).and_then(|v| match v {
            0 => Some(GrainLevel::Off),
            32 => Some(GrainLevel::Weak),
            64 => Some(GrainLevel::Strong),
            _ => None,
        }),
        grain_size: ifd.i64(GRAIN_SIZE).and_then(|v| match v {
            16 => Some(GrainSize::Small),
            32 => Some(GrainSize::Large),
            _ => None,
        }),
        color_chrome: ifd.i64(COLOR_CHROME).and_then(effect_level),
        color_chrome_fx_blue: ifd.i64(COLOR_CHROME_FX_BLUE).and_then(effect_level),
        wb_shift_red,
        wb_shift_blue,
        ..FujiRecipe::default()
    }
}

/// `FilmMode` (`0x1401`) → film simulation. The old studio-portrait modes have no look here.
fn film_mode_sim(v: u16) -> Option<FilmSimId> {
    Some(match v {
        0x000 => FilmSimId::Provia,
        0x120 => FilmSimId::Astia,
        0x200 | 0x400 => FilmSimId::Velvia,
        0x500 => FilmSimId::ProNegStd,
        0x501 => FilmSimId::ProNegHi,
        0x600 => FilmSimId::ClassicChrome,
        0x700 => FilmSimId::Eterna,
        0x800 => FilmSimId::ClassicNeg,
        0x900 => FilmSimId::EternaBleachBypass,
        0xa00 => FilmSimId::NostalgicNeg,
        0xb00 => FilmSimId::RealaAce,
        _ => return None,
    })
}

/// The monochrome codes of `0x1003`: the film simulation and its filter.
fn mono_code(v: u16) -> Option<(FilmSimId, Option<MonoFilter>)> {
    Some(match v {
        0x300 => (FilmSimId::Monochrome, None),
        0x301 => (FilmSimId::Monochrome, Some(MonoFilter::Red)),
        0x302 => (FilmSimId::Monochrome, Some(MonoFilter::Yellow)),
        0x303 => (FilmSimId::Monochrome, Some(MonoFilter::Green)),
        0x310 => (FilmSimId::Monochrome, Some(MonoFilter::Sepia)),
        0x500 => (FilmSimId::Acros, None),
        0x501 => (FilmSimId::AcrosR, Some(MonoFilter::Red)),
        0x502 => (FilmSimId::AcrosY, Some(MonoFilter::Yellow)),
        0x503 => (FilmSimId::AcrosG, Some(MonoFilter::Green)),
        _ => return None,
    })
}

/// The colour step of `0x1003` (`0x8000`, "as film simulation", is no step).
fn color_step(v: u16) -> Option<f32> {
    Some(match v {
        0x000 => 0.0,
        0x080 => 1.0,
        0x100 => 2.0,
        0x0c0 => 3.0,
        0x0e0 => 4.0,
        0x180 => -1.0,
        0x200 | 0x400 => -2.0,
        0x4c0 => -3.0,
        0x4e0 => -4.0,
        _ => return None,
    })
}

fn sharpness_step(v: u16) -> Option<i16> {
    Some(match v {
        0x00 => -4,
        0x01 => -3,
        0x02 => -2,
        0x82 => -1,
        0x03 => 0,
        0x84 => 1,
        0x04 => 2,
        0x05 => 3,
        0x06 => 4,
        _ => return None,
    })
}

/// Clarity is stored ×1000.
fn clarity_step(v: i64) -> Option<i16> {
    (v % 1000 == 0 && (-5000..=5000).contains(&v)).then_some((v / 1000) as i16)
}

/// Highlight / shadow tone: 16 stored units per camera step with the opposite sign (stored −16 is +1);
/// half steps are multiples of 8. The camera dials run −2..+4.
fn tone_steps(v: i64) -> Option<f32> {
    (v % 8 == 0 && v.unsigned_abs() <= 64).then(|| (-(v as f32) / 16.0).clamp(-2.0, 4.0))
}

fn effect_level(v: i64) -> Option<EffectLevel> {
    match v {
        0 => Some(EffectLevel::Off),
        32 => Some(EffectLevel::Weak),
        64 => Some(EffectLevel::Strong),
        _ => None,
    }
}

/// White balance shift (red, blue). Newer cameras store each step ×20, older ones the step itself.
fn wb_shift(ifd: &Ifd) -> Option<(i16, i16)> {
    let v = ifd.value(WB_FINE_TUNE)?;
    let (red, blue) = (v.get_i64(0)?, v.get_i64(1)?);
    let wide = red.unsigned_abs() > 9 || blue.unsigned_abs() > 9;
    let (red, blue) = if wide && red % 20 == 0 && blue % 20 == 0 { (red / 20, blue / 20) } else { (red, blue) };
    let step = |s: i64| (-9..=9).contains(&s).then_some(s as i16);
    Some((step(red)?, step(blue)?))
}

/// Dynamic range in percent: a manual setting (`0x1402` = 1) names it in `0x1403`; otherwise `0x1402`
/// codes it. Auto and unknown codes are `None`.
fn dynamic_range(ifd: &Ifd) -> Option<u16> {
    match ifd.u16(DYNAMIC_RANGE_SETTING)? {
        0x001 => ifd.u16(DEVELOPMENT_DYNAMIC_RANGE).filter(|v| matches!(v, 100 | 200 | 400)),
        0x100 => Some(100),
        0x200 => Some(200),
        0x201 => Some(400),
        _ => None,
    }
}
