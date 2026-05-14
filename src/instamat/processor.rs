//! The build-time `.imp` → `BakedMaterial` asset processor.
//!
//! `ImpMaterialProcessor` is a **direct `impl Process`** (not
//! `LoadTransformAndSave`): the bake produces one self-contained multi-texture
//! asset and we want full control of the written bytes. The bevy_asset docs
//! call the direct `Process` impl the "low-level, maximally flexible" path
//! (`processor/process.rs:26-46`); `LoadTransformAndSave` exists for the
//! loader→transform→saver split, which does not fit a "fan-out to N textures
//! inside one file" shape.
//!
//! **Thread-safety.** The InstaMAT native runtime is single-instance per
//! process and is not `Send`/`Sync`-safe to call concurrently. Bevy's
//! `AssetProcessor` may invoke `process` concurrently for different assets, so
//! every bake is serialized through a single `Mutex<Option<InstaMat>>`, lazily
//! initialized on the first `process()` call. The runtime lives **only** here,
//! inside the processor — the realtime render loop never links or loads it.

use std::sync::Mutex;

use bevy::{
    asset::{
        io::Writer,
        processor::{Process, ProcessContext, ProcessError},
        AssetLoader, AsyncWriteExt,
    },
    prelude::*,
};
use serde::{Deserialize, Serialize};

use super::asset::ImpPackage;
use super::ffi::{InstaMat, InstaMatError};
use super::loader::{BakedMaterialLoader, ImpLoader};
use super::{bake, discovery, pbr_map};

/// Per-asset processor settings, stored in the `.imp.meta` file.
#[derive(Serialize, Deserialize)]
pub struct ImpProcessSettings {
    /// Square bake resolution in pixels. Default 1024.
    pub resolution: u32,
}

impl Default for ImpProcessSettings {
    fn default() -> Self {
        Self { resolution: 1024 }
    }
}

/// Drives `.imp` source packages through the InstaMAT runtime and writes a
/// self-contained `BakedMaterial` byte stream loadable by [`BakedMaterialLoader`].
#[derive(TypePath, Default)]
pub struct ImpMaterialProcessor {
    /// The InstaMAT runtime — lazily initialized, serialized across bakes.
    /// `None` until the first `process()` call.
    runtime: Mutex<Option<InstaMat>>,
}

impl Process for ImpMaterialProcessor {
    type Settings = ImpProcessSettings;
    type OutputLoader = BakedMaterialLoader;

    async fn process(
        &self,
        context: &mut ProcessContext<'_>,
        settings: &Self::Settings,
        writer: &mut Writer,
    ) -> Result<<BakedMaterialLoader as AssetLoader>::Settings, ProcessError> {
        // 1. Load the source `.imp` via the process-free `ImpLoader`. This is
        //    the path `ProcessContext::load_source_asset` is built for.
        let erased = context.load_source_asset::<ImpLoader>(&()).await?;
        let package: &ImpPackage = erased
            .get::<ImpPackage>()
            .expect("ImpLoader produces ImpPackage");
        let imp_path = package.source_path.clone();
        let resolution = settings.resolution;

        info!(
            "InstaMAT: baking {:?} at {}×{}",
            imp_path, resolution, resolution
        );

        // 2-4. Lock the runtime mutex, lazy-init the InstaMAT runtime, and bake.
        //      All of this is synchronous FFI work; it runs while holding the
        //      mutex so concurrent `process` calls for other `.imp`s serialize.
        let data = {
            let mut guard = self
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            if guard.is_none() {
                let paths = discovery::resolve().map_err(into_process_error)?;
                let insta = InstaMat::initialize(&paths).map_err(into_process_error)?;
                info!("InstaMAT: runtime initialized (SDK version {})", insta.sdk_version());
                *guard = Some(insta);
            }
            let insta = guard.as_ref().expect("runtime initialized just above");

            // 3. bake.rs: pkg.source_path → Vec<BakedChannel> at the bake resolution.
            let channels = bake::bake(insta, &imp_path, resolution).map_err(into_process_error)?;
            info!(
                "InstaMAT: bake produced {} image output(s): [{}]",
                channels.len(),
                channels
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );

            // 4. pbr_map.rs: assemble a `BakedMaterialData` from the channels.
            pbr_map::map_channels(&channels)
        };

        // 5. Serialize the `BakedMaterialData` to RON and write the byte stream.
        let ron = ron::ser::to_string(&data).map_err(|e| {
            ProcessError::AssetTransformError(Box::new(InstaMatError::ExecutionFailed(format!(
                "failed to serialize BakedMaterialData: {e}"
            ))))
        })?;
        writer
            .write_all(ron.as_bytes())
            .await
            .map_err(|e| ProcessError::AssetTransformError(Box::new(e)))?;

        info!("InstaMAT: wrote processed BakedMaterial for {:?}", imp_path);

        // 6. Return the (default) settings the BakedMaterialLoader loads with.
        Ok(())
    }
}

/// Maps an [`InstaMatError`] into a [`ProcessError`]. `AssetTransformError` is
/// the only `ProcessError` variant carrying an arbitrary boxed error
/// (`process.rs:165-167`). The [`InstaMatError::Unauthorized`] case is mapped
/// the same way, but its `Display` impl already makes the unauthorized state
/// unmistakable in the processor log — the Q4 "report explicitly, never
/// silently downgrade" requirement.
fn into_process_error(err: InstaMatError) -> ProcessError {
    if let InstaMatError::Unauthorized { .. } = &err {
        error!(
            "InstaMAT: HARD STOP — {err}. End-to-end verification cannot complete; \
             the bake is blocked on licensing. Not stubbing or faking textures."
        );
    } else {
        error!("InstaMAT: bake failed — {err}");
    }
    ProcessError::AssetTransformError(Box::new(err))
}
