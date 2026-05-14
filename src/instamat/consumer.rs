//! How the running app consumes the baked material.
//!
//! On `Startup` the app kicks off `asset_server.load::<BakedMaterial>(...)` for
//! the test `.imp` and spawns a sphere tagged [`InstaMatTarget`] to receive it.
//! In `Update`, [`apply_baked_materials`] watches the `Assets<BakedMaterial>`
//! collection; once the processed asset has loaded, it clones the inner
//! `Handle<StandardMaterial>` onto the target mesh via `MeshMaterial3d` — the
//! same idiom `scene.rs` uses for its flat-color materials, only here the
//! material carries the baked InstaMAT PBR textures.
//!
//! Both the `.imp` source-asset path and the consumer system are the greenfield
//! "textured material" slot the design fills — `scene.rs` only ever builds
//! flat-color `StandardMaterial`s with no texture handles.

use bevy::{prelude::*, solari::prelude::RaytracingMesh3d};

use super::asset::BakedMaterial;

/// The asset path of the InstaMAT package to bake and display. Resolved under
/// `assets/` — for the E2E test this is a gitignored symlink to the
/// user-supplied `Steampunk metal.IMP`.
const TEST_IMP_PATH: &str = "materials/steampunk_metal.imp";

/// Marker for the mesh entity that should receive the baked InstaMAT material.
#[derive(Component)]
pub struct InstaMatTarget;

/// Handle to the in-flight / loaded [`BakedMaterial`], plus a latch so the
/// material is applied exactly once.
#[derive(Resource)]
pub struct InstaMatMaterial {
    /// The `BakedMaterial` asset handle (the processed `.imp`).
    handle: Handle<BakedMaterial>,
    /// Set once the `StandardMaterial` has been assigned to the target mesh.
    applied: bool,
}

/// `Startup`: begin loading the processed `BakedMaterial` and spawn the sphere
/// that will display it. The sphere sits in the middle of the Solari scene so
/// the baked PBR textures are lit by the room's bounce lighting.
pub fn setup_instamat_demo(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    // Loading a `BakedMaterial` triggers the asset processor to bake the source
    // `.imp` (processed mode + `asset_processor` feature) before this resolves.
    let handle = asset_server.load::<BakedMaterial>(TEST_IMP_PATH);
    commands.insert_resource(InstaMatMaterial { handle, applied: false });

    // Solari needs UV_0 + TANGENT + 32-bit indices — `with_generated_tangents`
    // supplies them, exactly as `scene.rs` does.
    let sphere = meshes.add(
        Sphere::new(3.0)
            .mesh()
            .build()
            .with_generated_tangents()
            .unwrap(),
    );

    // The mesh is raytraced (BLAS for Solari) and rasterized for primary
    // visibility, mirroring `scene.rs::spawn_mesh`'s realtime path. It starts
    // with no material; `apply_baked_materials` assigns one once baked.
    commands.spawn((
        RaytracingMesh3d(sphere.clone()),
        Mesh3d(sphere),
        Transform::from_xyz(0.0, 4.0, 4.0),
        InstaMatTarget,
    ));
}

/// `Update`: once the `BakedMaterial` has loaded, clone its inner
/// `Handle<StandardMaterial>` onto every [`InstaMatTarget`] mesh. Runs every
/// frame but does its work exactly once (latched by `InstaMatMaterial::applied`).
pub fn apply_baked_materials(
    mut state: Option<ResMut<InstaMatMaterial>>,
    baked: Res<Assets<BakedMaterial>>,
    targets: Query<Entity, With<InstaMatTarget>>,
    mut commands: Commands,
) {
    let Some(state) = state.as_mut() else {
        return;
    };
    if state.applied {
        return;
    }
    let Some(baked_material) = baked.get(&state.handle) else {
        return; // still baking / loading
    };

    let material = baked_material.material.clone();
    let mut count = 0;
    for entity in &targets {
        commands.entity(entity).insert(MeshMaterial3d(material.clone()));
        count += 1;
    }
    state.applied = true;
    info!(
        "InstaMAT: applied baked StandardMaterial to {} target mesh(es)",
        count
    );
}
