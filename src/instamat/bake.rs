//! Drives one `.imp` package through the InstaMAT native runtime and pulls out
//! its baked PBR texture channels. Pure "InstaMAT in, `Vec<BakedChannel>` out" —
//! no Bevy types here; `pbr_map.rs` turns the channels into a `BakedMaterial`.
//!
//! The flow mirrors the native-interface call sequence
//! (`InstaMAT_Utilities.py:2556-2616`):
//!
//! ```text
//!   AllocPackageFromFile            (ffi::InstaMat::load_package)
//!   GetGraphObjectsForPackage       (Package::graph_objects) — pick first graph
//!   AllocElementExecution           (Package::alloc_execution)
//!   SetExecutionFormat              (Execution::set_format)
//!   ExecuteElementExecutionForKey   (Execution::execute)
//!   GetOutputParameterDefinitionsForKey  (Execution::image_outputs)
//!   GetTextureDataForOutputParameter     (Execution::texture_bytes) — per output
//!   DeallocElementExecution / DeallocPackageFromFile  (RAII Drop)
//! ```
//!
//! "Pick the first graph object" is the v1 rule from the design; for the
//! single-material E2E package (`Steampunk metal.IMP`) it resolves to exactly
//! that one material.

use std::path::Path;

use super::ffi::types::{ColorSpace, ExecutionFormat, PixelType};
use super::ffi::{InstaMat, InstaMatError};

/// One baked texture channel pulled from an InstaMAT element execution — the
/// raw output before PBR-channel mapping. Owns its pixel bytes.
#[derive(Debug, Clone)]
pub struct BakedChannel {
    /// The InstaMAT output parameter name (e.g. `"Base Color"`, `"Normal"`),
    /// matched case-insensitively to a `StandardMaterial` channel in `pbr_map`.
    pub name: String,
    /// Texture width in pixels (the bake resolution).
    pub width: u32,
    /// Texture height in pixels (the bake resolution).
    pub height: u32,
    /// Pixel layout of [`Self::bytes`] as the SDK reported it. `None` if the
    /// SDK returned an unrecognized `PixelType` discriminant.
    pub pixel_type: Option<PixelType>,
    /// Color space the SDK reported for this output. `None` if unrecognized.
    pub color_space: Option<ColorSpace>,
    /// Raw pixel bytes — exactly `OutputParameterDefinition.size` bytes.
    pub bytes: Vec<u8>,
}

/// Bakes the first graph object of the `.imp` at `imp_path` at `resolution` ×
/// `resolution`, returning every image output as a [`BakedChannel`].
///
/// `insta` is a live, initialized InstaMAT runtime (the caller — the asset
/// processor — owns it behind a `Mutex` and serializes all bakes).
///
/// Uses [`ExecutionFormat::Normalized8`] (8-bit) for v1: smallest output,
/// matching the `Rgba8*` `TextureFormat`s `pbr_map` selects.
pub fn bake(
    insta: &InstaMat,
    imp_path: &Path,
    resolution: u32,
) -> Result<Vec<BakedChannel>, InstaMatError> {
    // AllocPackageFromFile — RAII Package, dropped (DeallocPackageFromFile) at
    // end of scope.
    let package = insta.load_package(imp_path)?;

    // GetGraphObjectsForPackage → pick the first graph object (v1 rule).
    let graphs = package.graph_objects()?;
    let first = graphs.first().ok_or(InstaMatError::NoGraphObjects)?;

    // A caller-chosen, stable execution-key handle for this bake.
    let execution_key = format!("bevy-naadf-bake::{}", first.id);

    // AllocElementExecution — RAII Execution, dropped (DeallocElementExecution)
    // at end of scope.
    let execution = package.alloc_execution(&execution_key, &first.id)?;

    // SetExecutionFormat → ExecuteElementExecutionForKey.
    execution.set_format(resolution, resolution, ExecutionFormat::Normalized8)?;
    execution.execute()?;

    // GetOutputParameterDefinitionsForKey (image outputs only) →
    // GetTextureDataForOutputParameter per output.
    let outputs = execution.image_outputs()?;
    let mut channels = Vec::with_capacity(outputs.len());
    for output in outputs {
        // The SDK fills `.size` with the exact byte count of the buffer it
        // expects (interface.py:262); pass `.index` as the parameter index
        // (the Blender plugin passes `output.Index` — InstaMAT_Utilities.py:2899).
        let bytes = execution.texture_bytes(&output.name, output.index, output.size)?;
        channels.push(BakedChannel {
            name: output.name,
            width: resolution,
            height: resolution,
            pixel_type: output.pixel_type,
            color_space: output.color_space,
            bytes,
        });
    }

    Ok(channels)
}
