//! InstaMAT → Bevy integration.
//!
//! Bakes `.imp` (InstaMAT Package) files into [`StandardMaterial`]s at build
//! time, by driving the InstaMAT native runtime through its C-ABI wrapper
//! (`libInstaMATNativeInterface.so`). The wrapper is `dlopen`ed at runtime via
//! `libloading` (no `build.rs`, no link-time native dependency), and the whole
//! integration is gated behind the optional `instamat` Cargo feature so the
//! crate still compiles and the app still runs when InstaMAT Studio is absent —
//! exactly the discovery-and-degradation convention the `dlss` feature uses.
//!
//! Pipeline shape (Q3 — build-time `AssetProcessor`):
//!
//! ```text
//!   assets/materials/foo.imp                (source asset — ImpPackage / ImpLoader)
//!        │  ImpMaterialProcessor::process   (drives InstaMAT, bakes PBR textures)
//!        ▼
//!   imported_assets/Default/.../foo.imp     (BakedMaterial — embeds texture bytes)
//!        │  BakedMaterialLoader::load       (pure Rust — no InstaMAT, no dlopen)
//!        ▼
//!   StandardMaterial + Image sub-assets     (consumed by the running Bevy app)
//! ```
//!
//! The InstaMAT runtime lives **only** inside the `AssetProcessor` thread (owned
//! by `ImpMaterialProcessor`); the realtime render loop never links or loads it.

#[cfg(feature = "instamat")]
mod asset;
#[cfg(feature = "instamat")]
mod bake;
#[cfg(feature = "instamat")]
mod consumer;
#[cfg(feature = "instamat")]
mod discovery;
#[cfg(feature = "instamat")]
mod ffi;
#[cfg(feature = "instamat")]
mod loader;
#[cfg(feature = "instamat")]
mod pbr_map;
#[cfg(feature = "instamat")]
mod processor;

#[cfg(feature = "instamat")]
use bevy::prelude::*;

// ---- feature on ----------------------------------------------------------

/// Wires the InstaMAT asset pipeline into the app: registers the `ImpPackage`
/// and `BakedMaterial` asset types, the `.imp` loaders, and the
/// `ImpMaterialProcessor` build-time processor.
#[cfg(feature = "instamat")]
pub struct InstaMatPlugin;

#[cfg(feature = "instamat")]
impl Plugin for InstaMatPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<asset::ImpPackage>()
            .init_asset::<asset::BakedMaterial>()
            .register_asset_loader(loader::ImpLoader)
            .register_asset_loader(loader::BakedMaterialLoader)
            // `register_asset_processor` / `set_default_asset_processor` are
            // no-ops at runtime if the `AssetProcessor` resource is absent
            // (bevy_asset lib.rs:600-605,627-632) — safe whether or not the
            // binary was launched in processed mode.
            .register_asset_processor(processor::ImpMaterialProcessor::default())
            .set_default_asset_processor::<processor::ImpMaterialProcessor>("imp");

        app.add_systems(Startup, consumer::setup_instamat_demo)
            .add_systems(Update, consumer::apply_baked_materials);
    }
}

/// The [`AssetPlugin`] the app must run under for the InstaMAT build-time bake
/// to happen: processed mode with the asset processor forced on. Applied via
/// `DefaultPlugins.set(instamat::asset_plugin())` in `main`.
#[cfg(feature = "instamat")]
pub fn asset_plugin() -> AssetPlugin {
    AssetPlugin {
        mode: bevy::asset::AssetMode::Processed,
        use_asset_processor_override: Some(true),
        ..default()
    }
}

// ---- feature off (no-op shell) ------------------------------------------

/// No-op when the crate is built without InstaMAT support.
#[cfg(not(feature = "instamat"))]
pub struct InstaMatPlugin;

#[cfg(not(feature = "instamat"))]
impl bevy::prelude::Plugin for InstaMatPlugin {
    fn build(&self, _app: &mut bevy::prelude::App) {}
}

/// The default (unprocessed) [`AssetPlugin`] when InstaMAT support is off — the
/// app does no build-time asset processing.
#[cfg(not(feature = "instamat"))]
pub fn asset_plugin() -> bevy::prelude::AssetPlugin {
    bevy::prelude::AssetPlugin::default()
}
