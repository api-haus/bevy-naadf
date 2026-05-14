//! Bevy asset types for the InstaMAT pipeline.
//!
//! - [`ImpPackage`] — the *source* asset: a `.imp` package loaded verbatim from
//!   disk by `ImpLoader`. The asset processor reads this and bakes it.
//! - [`BakedMaterialData`] / [`BakedTexture`] — the *on-disk processed form*:
//!   a plain serde struct the processor writes (RON) and `BakedMaterialLoader`
//!   reads. It embeds every baked texture's pixels, so the processed `.imp` is
//!   one self-contained file (Bevy 0.19 `AssetSaver` writes exactly one byte
//!   stream — it cannot emit sibling texture files).
//! - [`BakedMaterial`] — the *runtime* asset: just a handle to the
//!   `StandardMaterial` that `BakedMaterialLoader` constructs from the data.

use std::path::PathBuf;

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// The source `.imp` asset — loaded verbatim by `ImpLoader`, consumed by the
/// `ImpMaterialProcessor`.
#[derive(Asset, TypePath, Debug)]
pub struct ImpPackage {
    /// Absolute path to the `.imp` on disk. The bake step needs a real file
    /// path to hand InstaMAT's `AllocPackageFromFile` — InstaMAT cannot ingest
    /// a byte buffer.
    pub source_path: PathBuf,
    /// Raw `.imp` bytes. Kept so the asset hash changes when the `.imp` changes,
    /// which is what triggers the processor to re-bake.
    pub bytes: Vec<u8>,
}

/// The on-disk processed form: written by `ImpMaterialProcessor` (as RON),
/// read back by `BakedMaterialLoader`. Self-contained — embeds the baked
/// texture pixels for every PBR channel InstaMAT emitted.
#[derive(Serialize, Deserialize, Debug, Default)]
pub struct BakedMaterialData {
    /// sRGB base color / albedo.
    pub base_color: Option<BakedTexture>,
    /// Linear metallic+roughness, packed: roughness in G, metallic in B
    /// (Bevy's `StandardMaterial` sampling convention).
    pub metallic_roughness: Option<BakedTexture>,
    /// Linear tangent-space normal map.
    pub normal_map: Option<BakedTexture>,
    /// Linear ambient-occlusion map.
    pub occlusion: Option<BakedTexture>,
    /// sRGB emissive map.
    pub emissive: Option<BakedTexture>,
    /// Scalar roughness fallback for when InstaMAT emitted no roughness output.
    pub perceptual_roughness: f32,
    /// Scalar metallic fallback for when InstaMAT emitted no metallic output.
    pub metallic: f32,
}

/// One baked texture inside [`BakedMaterialData`] — pixels plus the metadata
/// needed to rebuild a `bevy_image::Image`.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct BakedTexture {
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// `wgpu` `TextureFormat`, stored as its stable u32 discriminant via
    /// [`crate::instamat::pbr_map::texture_format`] — RON-friendly, no wgpu
    /// type in the serde surface.
    pub format: u32,
    /// Raw pixel bytes, tightly packed for `width × height` at `format`.
    pub pixels: Vec<u8>,
}

/// The runtime asset held in `Assets<BakedMaterial>`: a handle to the
/// `StandardMaterial` that `BakedMaterialLoader` builds (with its `Image`
/// sub-assets) from a [`BakedMaterialData`].
#[derive(Asset, TypePath)]
pub struct BakedMaterial {
    /// The constructed PBR material — assign this to a mesh.
    pub material: Handle<StandardMaterial>,
}
