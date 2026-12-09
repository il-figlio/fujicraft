# FujiCraft

FujiCraft adds Fujifilm camera support to LightCraft. It reads the in-camera recipe a Fujifilm camera records in its files, offers sixteen film looks as develop profiles, and sets a photo's develop settings to match its recipe. It is the first camera-vendor adapter; the same trait serves other vendors.

It is pure Rust under MIT OR Apache-2.0. It ships no LUT files, no camera or vendor data and no photos. Film simulation names identify the camera setting a file records; they are Fujifilm's names, used only to say which setting was read. FujiCraft is not affiliated with Fujifilm.

## Crate

`crates/fujicraft` is `lightcraft-fujicraft`, a layer 2 crate. It depends on `lightcraft-pipeline` (to register LUT profiles), `lightcraft-develop`, `lightcraft-color` and `craft-tiff`. It sits beside `pipeline` in L2 (`xtask/src/layers.rs`) and uses no UI crate.

| Module | What it does |
|---|---|
| `makernote` | Reads the recipe from a RAF, a JPEG or a TIFF-structured EXIF block |
| `sims` | The sixteen looks, their procedural 3D LUTs and their registration |
| `recipe` | Applies a recipe to `DevelopSettings` and reports each change |
| `adapter` | The `CameraVendorAdapter` trait, `FujiCraftAdapter` and `AdapterRegistry` |

## MakerNote reader

`inspect_bytes(&[u8])` and `inspect_file(&Path)` return a `FujiRecipe`.

- **RAF.** The header's bytes 84..88 and 88..92 give the embedded JPEG's offset and length. `inspect_file` reads the 92-byte header, then at most 2 MiB from the start of that JPEG. It never reads the sensor data.
- **JPEG.** The first APP1 `Exif` segment before the scan.
- **EXIF.** IFD0 gives `Make` and `Model`; the Exif IFD gives `LensModel` and `MakerNote`. IFDs are walked by `craft-tiff`'s bounded reader.
- **MakerNote.** `FUJIFILM`, then a little-endian IFD offset; offsets count from the start of the note.

| Field | Tag | Meaning |
|---|---|---|
| `film_sim`, `film_mode_raw` | `0x1401`, `0x1003` | Film simulation. The monochrome codes in `0x1003` take precedence |
| `mono_filter` | `0x1003` | Red, yellow or green filter, or sepia |
| `dynamic_range` | `0x1402`, `0x1403` | 100, 200 or 400. `0x1403` holds the value when `0x1402` says manual |
| `highlight_tone`, `shadow_tone` | `0x1041`, `0x1040` | Camera steps −2..+4. The tag stores −16 per +1 step, half steps allowed |
| `saturation_step` | `0x1003` | Colour −4..+4 (colour looks only) |
| `sharpness_step` | `0x1001` | −4..+4 |
| `clarity_step` | `0x100F` | −5..+5 (stored ×1000) |
| `grain_roughness`, `grain_size` | `0x1047`, `0x104C` | Off / weak / strong; small / large |
| `color_chrome`, `color_chrome_fx_blue` | `0x1048`, `0x104E` | Off / weak / strong |
| `wb_shift_red`, `wb_shift_blue` | `0x100A` | −9..+9. Newer cameras store ×20 |

A value the reader does not know is left as `None`. A file without a Fujifilm MakerNote gives `FujiError::NotFujifilm` with the make it found. Damaged, truncated or random input gives an error and never panics. The integration tests sweep every truncation, single-byte corruptions and random bodies.

## Film looks

| Key | Name | Profile id |
|---|---|---|
| `provia` | Provia / Standard | `lut:fuji-provia` |
| `velvia` | Velvia / Vivid | `lut:fuji-velvia` |
| `astia` | Astia / Soft | `lut:fuji-astia` |
| `classic_chrome` | Classic Chrome | `lut:fuji-classic-chrome` |
| `pro_neg_hi` | PRO Neg. Hi | `lut:fuji-pro-neg-hi` |
| `pro_neg_std` | PRO Neg. Std | `lut:fuji-pro-neg-std` |
| `classic_neg` | Classic Negative | `lut:fuji-classic-neg` |
| `eterna` | ETERNA / Cinema | `lut:fuji-eterna` |
| `eterna_bleach_bypass` | ETERNA Bleach Bypass | `lut:fuji-eterna-bleach-bypass` |
| `nostalgic_neg` | Nostalgic Neg. | `lut:fuji-nostalgic-neg` |
| `reala_ace` | REALA ACE | `lut:fuji-reala-ace` |
| `acros` | ACROS | `lut:fuji-acros` |
| `acros_r` | ACROS + R Filter | `lut:fuji-acros-r` |
| `acros_g` | ACROS + G Filter | `lut:fuji-acros-g` |
| `acros_y` | ACROS + Ye Filter | `lut:fuji-acros-y` |
| `monochrome` | Monochrome | `lut:fuji-monochrome` |

Each look is a 17×17×17 LUT from display sRGB to display sRGB, built at run time (about 0.6 ms each) from a few parameters. Those are a monotonic tone curve on OkLab lightness, a chroma scale, hue bands that scale, rotate and lighten one family of colours, and shadow and highlight tints. The monochrome looks mix the linear channels with their filter's weights. The parameters are our own reading of each look's published character; nothing is measured from a camera or copied from another LUT. They are approximations, not reproductions of the camera's rendering.

- `register_all_luts()` registers all sixteen with `lightcraft_pipeline::lut`. It is idempotent and re-registers a profile that is missing or was replaced.
- `FilmSimId::apply_to_settings(&mut settings, amount)` selects the profile at `amount` percent (0..200). It sets the treatment to colour or B&W. A filtered monochrome look also sets its B&W mix, and the ACROS looks add a fine grain to a photo that has none.

## Matching the in-camera recipe

`apply_in_camera_recipe(&recipe, &mut settings)` applies the film simulation, defaulting to Provia / Standard and saying so. It then maps the other settings onto LightCraft controls through `lightcraft_develop::controls::set`, so every value stays inside its control's range.

| Camera setting | Controls |
|---|---|
| Highlight tone, dynamic range | `light.highlights` (DR200 and DR400 hold highlights back) |
| Shadow tone | `light.shadows` |
| Colour | `color.saturation` |
| Clarity | `effects.clarity` |
| Sharpness | `detail.sharpenAmount` |
| Grain effect | `grain.amount`, `grain.roughness`, `grain.size` |
| Colour chrome effect | `mixer.<band>.lum` and `.sat` for red, orange, yellow, green, purple and magenta |
| Colour chrome FX blue | `mixer.blue.lum`, `mixer.aqua.lum`, `mixer.blue.sat` |
| White balance shift | `wb.temp` and `wb.tint`, relative to the current white balance; mode becomes Custom |
| Monochrome filter | `bw.<band>` |

The returned `RecipePatch` lists every control set, with its value and the camera setting it came from. It also gives a readable explanation. Settings the file records but FujiCraft does not reproduce, such as sepia toning or colour chrome on a monochrome look, are listed in `not_matched`. The function is pure and deterministic.

## Camera-vendor adapters

```rust
pub trait CameraVendorAdapter: Send + Sync {
    fn id(&self) -> &'static str;          // "io.github.il-figlio.fujicraft"
    fn name(&self) -> &'static str;        // "FujiCraft"
    fn vendor(&self) -> &'static str;      // "FUJIFILM"
    fn matches_make(&self, make: &str) -> bool;
    fn register_looks(&self) -> usize;
    fn list_looks(&self) -> Vec<LookSummary>;
    fn inspect_file_json(&self, path: &Path) -> Result<serde_json::Value, FujiError>;
    fn match_file_into_settings(&self, path: &Path, settings: &mut DevelopSettings) -> Result<RecipePatch, FujiError>;
}
```

`AdapterRegistry::with_builtin()` holds `FujiCraftAdapter`. `register` adds another vendor's adapter and refuses a duplicate id. `for_make` finds the adapter for an EXIF make, and `list_looks` and `register_all_looks` cover every adapter. An adapter never edits engine state itself. The engine calls it and records the settings change as one undoable edit, so the GUI, the CLI and automation share one path.

## Extension manifest

`extensions/fujicraft/craft-ext.toml` declares the package for `storytold/craft-extensions`: id `io.github.il-figlio.fujicraft`, version 0.1.0, MIT OR Apache-2.0, for LightCraft. It has three contributions:

- `fujifilm-sims` (Data): the sixteen look profiles.
- `fujifilm-lut-transform` (Transform): the look as a typed sRGB pixel transform.
- `fujifilm-match-recipe` (Session): reads the photo's MakerNote and sets develop controls as one undoable edit.

The manifest is provisional. The shipped package contract (`craft-extension.json`, schema 1) has no contribution list yet, and the plug-in host is not built. Until then the code ships inside LightCraft.

## CLI and automation

```sh
lightcraft-cli fuji sims --json
lightcraft-cli fuji inspect PHOTO.RAF
lightcraft-cli render PHOTO.RAF -o LOOK.jpg --fuji-sim classic_chrome --fuji-amount 75
lightcraft-cli render PHOTO.RAF -o MATCH.jpg --fuji-match
```

`--fuji-match` describes the approximation and any unmatched settings on stderr. It cannot be combined with
`--fuji-sim`. Both run after a preset or settings file and before explicit `--set` overrides.

The engine registry and desktop `--control` expose `fuji.list_sims`, `fuji.inspect` (which accepts an optional
photo `id`), `fuji.apply_sim`, and `fuji.match_recipe`. The two edits target only the active photo and take one
undo step each. `develop.profile` also accepts the `lut:fuji-…` IDs; use `fuji.apply_sim` to set treatment and
filter controls together with the profile.

MCP supports listing and applying looks through `command_run` or `--command-tools`. Recipe inspection and
matching are unavailable through MCP until its backends enforce automation filesystem roots; use the local CLI
or direct desktop control for those operations.

## Contributing

- Run `cargo test -p lightcraft-fujicraft`, `cargo clippy -p lightcraft-fujicraft --all-targets -- -D warnings`, `cargo fmt --all -- --check`, `cargo xtask layers` and `cargo xtask roots`.
- Tests live in one binary, `crates/fujicraft/tests/it/main.rs`. They build every fixture in code; never add camera files or personal photos.
- A new MakerNote field needs a public description of the tag. Do not read third-party metadata code, and never GPL code (`AGENTS.md`, clean room).
- Look changes should keep the LUT tests passing: bounded, monotonic on grey, distinct from each other, and true to each look's relations, such as Velvia more colourful than Provia.
