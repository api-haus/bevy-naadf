//! The two `.imp` asset loaders.
//!
//! - [`ImpLoader`] loads a `.imp` *source* asset into an [`ImpPackage`] with **no
//!   InstaMAT work** — it just reads the bytes and records the path. This is
//!   the "load source asset without processing" half of the pipeline that
//!   `ProcessContext::load_source_asset` invokes inside the asset processor.
//! - [`BakedMaterialLoader`] loads the *processed* output: it deserializes the
//!   [`BakedMaterialData`] the processor wrote (RON), rebuilds a `bevy_image::Image`
//!   for every embedded texture as a labeled sub-asset, constructs a
//!   `StandardMaterial` pointing at those images (also a labeled sub-asset), and
//!   returns a [`BakedMaterial`] handle to it. All pure Rust — no InstaMAT, no
//!   `dlopen` in the running app.
//!
//! Both register for the `imp` extension. Bevy disambiguates source vs.
//! processed by the `.meta` file's `AssetAction`: the processor writes a meta
//! naming `BakedMaterialLoader` as the output loader, so a processed `.imp`
//! loads as `BakedMaterial`, while an unprocessed source `.imp` would load via
//! `ImpLoader`. The running app is in processed mode, so it only sees the
//! processed side.

use bevy::{
    asset::{io::Reader, AssetLoader, LoadContext, RenderAssetUsages},
    image::Image,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};

use super::asset::{BakedMaterial, BakedMaterialData, BakedTexture, ImpPackage};
use super::pbr_map::texture_format;

/// Loads a `.imp` source package verbatim into an [`ImpPackage`] — no bake.
#[derive(Default, TypePath)]
pub struct ImpLoader;

impl AssetLoader for ImpLoader {
    type Asset = ImpPackage;
    type Settings = ();
    type Error = std::io::Error;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<ImpPackage, std::io::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        // `load_context.path()` is the asset-relative `AssetPath`; the processor
        // needs an absolute filesystem path for InstaMAT's `AllocPackageFromFile`.
        // The source asset always lives under the `assets/` folder, so resolve
        // it against the canonicalized assets root.
        let rel = load_context.path().path().to_path_buf();
        let source_path = std::fs::canonicalize(std::path::Path::new("assets").join(&rel))
            .unwrap_or_else(|_| std::path::Path::new("assets").join(&rel));
        Ok(ImpPackage { source_path, bytes })
    }

    fn extensions(&self) -> &[&str] {
        &["imp"]
    }
}

/// Errors from [`BakedMaterialLoader::load`]. Hand-written (no `thiserror`
/// dependency) — `AssetLoader::Error` only needs `Into<BevyError>`, which any
/// `std::error::Error` satisfies.
#[derive(Debug)]
pub enum BakedMaterialLoadError {
    /// The processed byte stream could not be read.
    Io(std::io::Error),
    /// The RON-serialized [`BakedMaterialData`] could not be deserialized.
    Ron(ron::error::SpannedError),
}

impl std::fmt::Display for BakedMaterialLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "failed to read processed BakedMaterial bytes: {e}"),
            Self::Ron(e) => write!(f, "failed to deserialize BakedMaterialData (RON): {e}"),
        }
    }
}

impl std::error::Error for BakedMaterialLoadError {}

impl From<std::io::Error> for BakedMaterialLoadError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<ron::error::SpannedError> for BakedMaterialLoadError {
    fn from(e: ron::error::SpannedError) -> Self {
        Self::Ron(e)
    }
}

/// Loads the processed output: RON-deserializes [`BakedMaterialData`] and
/// rebuilds the `StandardMaterial` + `Image` sub-assets.
#[derive(Default, TypePath)]
pub struct BakedMaterialLoader;

impl AssetLoader for BakedMaterialLoader {
    type Asset = BakedMaterial;
    type Settings = ();
    type Error = BakedMaterialLoadError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<BakedMaterial, BakedMaterialLoadError> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        let data: BakedMaterialData = ron::de::from_bytes(&bytes)?;

        // Rebuild each embedded texture as a labeled `Image` sub-asset.
        let base_color = data
            .base_color
            .map(|t| add_texture(load_context, "base-color", t));
        let metallic_roughness = data
            .metallic_roughness
            .map(|t| add_texture(load_context, "metallic-roughness", t));
        let normal_map = data
            .normal_map
            .map(|t| add_texture(load_context, "normal", t));
        let occlusion = data
            .occlusion
            .map(|t| add_texture(load_context, "occlusion", t));
        let emissive = data
            .emissive
            .map(|t| add_texture(load_context, "emissive", t));

        // A textured emissive needs a non-black `emissive` color to be visible;
        // when an emissive map is present, drive it at white.
        let emissive_color = if emissive.is_some() {
            LinearRgba::WHITE
        } else {
            LinearRgba::BLACK
        };

        // Build the StandardMaterial with whatever texture handles we have.
        // Scalar roughness/metallic stand in for channels InstaMAT didn't emit.
        let material = StandardMaterial {
            base_color_texture: base_color,
            metallic_roughness_texture: metallic_roughness,
            normal_map_texture: normal_map,
            occlusion_texture: occlusion,
            emissive_texture: emissive,
            perceptual_roughness: data.perceptual_roughness,
            metallic: data.metallic,
            emissive: emissive_color,
            ..default()
        };
        let material = load_context.add_labeled_asset("material".to_string(), material);

        Ok(BakedMaterial { material })
    }

    fn extensions(&self) -> &[&str] {
        &["imp"]
    }
}

/// Builds a `bevy_image::Image` from a [`BakedTexture`] and registers it as a
/// labeled sub-asset of the processed `.imp`, returning its handle.
fn add_texture(
    load_context: &mut LoadContext<'_>,
    label: &str,
    tex: BakedTexture,
) -> Handle<Image> {
    let format = match tex.format {
        texture_format::RGBA8_UNORM_SRGB => TextureFormat::Rgba8UnormSrgb,
        // RGBA8_UNORM and any unrecognized discriminant fall back to linear
        // RGBA8 — the safe default for non-color data.
        _ => TextureFormat::Rgba8Unorm,
    };
    let image = Image::new(
        Extent3d {
            width: tex.width,
            height: tex.height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        tex.pixels,
        format,
        RenderAssetUsages::default(),
    );
    load_context.add_labeled_asset(format!("{label}-texture"), image)
}
