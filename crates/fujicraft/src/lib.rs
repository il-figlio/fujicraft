//! FujiCraft: Fujifilm camera support for LightCraft, as a camera-vendor adapter.
//!
//! - [`makernote`] reads the in-camera recipe (film simulation, tone, grain, colour effects, white
//!   balance shift, dynamic range) from the Fujifilm MakerNote of a RAF or JPEG. A RAF is read
//!   sparsely: its header, then the EXIF segment of the embedded JPEG, never the sensor data.
//! - [`sims`] defines sixteen film looks, each a procedural 17×17×17 3D LUT built from our own
//!   tone and colour curves (no camera, vendor or third-party data), registered with the pipeline as
//!   `lut:fuji-…` profiles.
//! - [`recipe`] turns a detected recipe into LightCraft develop settings and reports every control
//!   it changed, and what it could not reproduce.
//! - [`adapter`] is the vendor-neutral [`CameraVendorAdapter`] trait, the Fujifilm implementation
//!   and a registry that holds several vendors' adapters.
//!
//! Film simulation names identify the camera setting a file records; they are Fujifilm's names,
//! used only to say which setting was read. This crate is not affiliated with Fujifilm.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod adapter;
pub mod makernote;
pub mod recipe;
pub mod sims;

pub use adapter::{AdapterRegistry, CameraVendorAdapter, FUJICRAFT_ID, FujiCraftAdapter, LookSummary};
pub use makernote::{EffectLevel, FujiRecipe, GrainLevel, GrainSize, MonoFilter, inspect_bytes, inspect_file};
pub use recipe::{ControlChange, RecipePatch, apply_in_camera_recipe};
pub use sims::{FilmSimId, FilmSimSpec, register_all_luts};

/// Why a file's recipe could not be read or applied.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FujiError {
    /// The file could not be opened or read.
    #[error("cannot read {path}: {message}")]
    Io { path: String, message: String },
    /// Not a RAF, JPEG or TIFF/EXIF block.
    #[error("not a RAF, JPEG or EXIF file")]
    UnsupportedFormat,
    /// The container was recognised but its structure is damaged or truncated.
    #[error("damaged file: {0}")]
    Malformed(&'static str),
    /// No EXIF metadata was found.
    #[error("the file has no EXIF metadata")]
    NoExif,
    /// EXIF is present but holds no Fujifilm MakerNote (another make, or the note was stripped).
    #[error("no Fujifilm MakerNote (camera make: {})", make.as_deref().unwrap_or("unknown"))]
    NotFujifilm { make: Option<String> },
    /// The result could not be serialised.
    #[error("cannot serialise the result: {0}")]
    Serialize(String),
    /// A registry already holds an adapter with this id.
    #[error("an adapter with id {0} is already registered")]
    DuplicateAdapter(String),
}
