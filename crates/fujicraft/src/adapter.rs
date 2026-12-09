//! Camera-vendor adapters: one trait every vendor extension implements (Fujifilm here; Sony, Nikon,
//! Ricoh… later), and a registry the app holds them in.
//!
//! An adapter recognises its vendor's files by EXIF make, registers its looks as pipeline profiles, lists
//! them, reads a file's in-camera recipe as JSON, and applies that recipe to develop settings. It never
//! touches the engine: the engine calls it and records the settings change as one undoable edit.

use std::path::Path;

use lightcraft_develop::DevelopSettings;
use serde::Serialize;
use serde_json::{Value, json};

use crate::FujiError;
use crate::makernote::inspect_file;
use crate::recipe::{RecipePatch, apply_in_camera_recipe};
use crate::sims::{FilmSimId, register_all_luts};

/// The FujiCraft extension id (the `storytold/craft-extensions` package id).
pub const FUJICRAFT_ID: &str = "io.github.il-figlio.fujicraft";

/// One look an adapter offers, vendor-neutral.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LookSummary {
    /// The adapter's [`CameraVendorAdapter::id`].
    pub adapter: String,
    /// Stable key within the adapter (`classic_chrome`).
    pub key: String,
    pub name: String,
    pub description: String,
    /// The profile id renders use (`lut:fuji-classic-chrome`).
    pub profile_id: String,
    pub monochrome: bool,
}

/// What a camera-vendor extension provides.
pub trait CameraVendorAdapter: Send + Sync {
    /// Reverse-DNS extension id (`io.github.il-figlio.fujicraft`).
    fn id(&self) -> &'static str;
    /// Display name.
    fn name(&self) -> &'static str;
    /// The EXIF make this adapter serves (`FUJIFILM`).
    fn vendor(&self) -> &'static str;
    /// Whether a file whose EXIF make is `make` belongs to this vendor.
    fn matches_make(&self, make: &str) -> bool;
    /// Make every look available as a pipeline profile; returns how many looks there are. Idempotent.
    fn register_looks(&self) -> usize;
    /// The looks, in display order.
    fn list_looks(&self) -> Vec<LookSummary>;
    /// The in-camera recipe of the file at `path`, as JSON.
    fn inspect_file_json(&self, path: &Path) -> Result<Value, FujiError>;
    /// Read the file's in-camera recipe and apply it to `settings`.
    fn match_file_into_settings(&self, path: &Path, settings: &mut DevelopSettings) -> Result<RecipePatch, FujiError>;
}

/// The Fujifilm adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct FujiCraftAdapter;

impl CameraVendorAdapter for FujiCraftAdapter {
    fn id(&self) -> &'static str {
        FUJICRAFT_ID
    }

    fn name(&self) -> &'static str {
        "FujiCraft"
    }

    fn vendor(&self) -> &'static str {
        "FUJIFILM"
    }

    /// `FUJIFILM`, `Fujifilm`, `FUJI PHOTO FILM CO., LTD.` and the like.
    fn matches_make(&self, make: &str) -> bool {
        let upper = make.trim().to_ascii_uppercase();
        upper.starts_with("FUJIFILM") || upper.split(|c: char| !c.is_ascii_alphanumeric()).next() == Some("FUJI")
    }

    fn register_looks(&self) -> usize {
        register_all_luts()
    }

    fn list_looks(&self) -> Vec<LookSummary> {
        FilmSimId::ALL
            .iter()
            .map(|s| LookSummary {
                adapter: FUJICRAFT_ID.to_string(),
                key: s.key().to_string(),
                name: s.name().to_string(),
                description: s.description().to_string(),
                profile_id: s.lut_profile_id().to_string(),
                monochrome: s.is_monochrome(),
            })
            .collect()
    }

    fn inspect_file_json(&self, path: &Path) -> Result<Value, FujiError> {
        let recipe = inspect_file(path)?;
        let look = recipe.film_sim.map(|s| json!({ "key": s.key(), "name": s.name(), "profile_id": s.lut_profile_id() }));
        let recipe = serde_json::to_value(&recipe).map_err(|e| FujiError::Serialize(e.to_string()))?;
        Ok(json!({ "adapter": FUJICRAFT_ID, "vendor": self.vendor(), "look": look, "recipe": recipe }))
    }

    fn match_file_into_settings(&self, path: &Path, settings: &mut DevelopSettings) -> Result<RecipePatch, FujiError> {
        let recipe = inspect_file(path)?;
        Ok(apply_in_camera_recipe(&recipe, settings))
    }
}

/// The camera-vendor adapters an app holds, in registration order.
#[derive(Default)]
pub struct AdapterRegistry {
    adapters: Vec<Box<dyn CameraVendorAdapter>>,
}

impl AdapterRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry with the adapters built into LightCraft (FujiCraft).
    pub fn with_builtin() -> Self {
        Self { adapters: vec![Box::new(FujiCraftAdapter)] }
    }

    /// Add an adapter; refused when one with the same id is already registered.
    pub fn register(&mut self, adapter: Box<dyn CameraVendorAdapter>) -> Result<(), FujiError> {
        if self.get(adapter.id()).is_some() {
            return Err(FujiError::DuplicateAdapter(adapter.id().to_string()));
        }
        self.adapters.push(adapter);
        Ok(())
    }

    /// The adapter with this id.
    pub fn get(&self, id: &str) -> Option<&dyn CameraVendorAdapter> {
        self.adapters.iter().find(|a| a.id() == id).map(|a| a.as_ref())
    }

    /// The first adapter that serves this EXIF make.
    pub fn for_make(&self, make: &str) -> Option<&dyn CameraVendorAdapter> {
        self.adapters.iter().find(|a| a.matches_make(make)).map(|a| a.as_ref())
    }

    pub fn adapters(&self) -> impl Iterator<Item = &dyn CameraVendorAdapter> {
        self.adapters.iter().map(|a| a.as_ref())
    }

    pub fn len(&self) -> usize {
        self.adapters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }

    /// Register every adapter's looks; returns the total number of looks.
    pub fn register_all_looks(&self) -> usize {
        self.adapters.iter().map(|a| a.register_looks()).sum()
    }

    /// Every adapter's looks, adapter by adapter.
    pub fn list_looks(&self) -> Vec<LookSummary> {
        self.adapters.iter().flat_map(|a| a.list_looks()).collect()
    }
}
