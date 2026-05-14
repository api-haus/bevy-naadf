//! Offline InstaMAT bake-tool internals — **dev-side only**.
//!
//! This module tree is compiled **only** as part of the `instamat_bake` binary
//! (`src/bin/instamat_bake.rs`), and **only** when the `instamat` Cargo feature
//! is on. The shippable game binary (`src/main.rs`) does not declare this module
//! at all — it pulls in zero InstaMAT / FFI / `libloading` / `image` code.
//!
//! The bake tool turns a `.imp` (InstaMAT Package) file plus the InstaMAT native
//! runtime into **plain PBR texture files on disk** (`base_color.png`,
//! `normal.png`, … + `material.ron`). It drives the InstaMAT native runtime
//! through its C-ABI wrapper (`libInstaMATNativeInterface.so`), `dlopen`ed at
//! runtime via `libloading` — no `build.rs`, no link-time native dependency.
//!
//! Pipeline shape (offline, dev machine):
//!
//! ```text
//!   <some>.imp
//!     │  discovery::resolve   — find the InstaMAT install from INSTAMAT_* env vars
//!     │  ffi::InstaMat        — dlopen wrapper, LoadLinkedLibrary, InitializeModules
//!     │  bake::bake           — load package, execute first graph object, pull bytes
//!     │  pbr_map::map_channels— classify outputs, expand RGB→RGBA, pack metallic/roughness
//!     │  bake_output::write   — encode per-channel PNGs + write material.ron
//!     ▼
//!   assets/materials/<name>/{base_color,normal,metallic_roughness,occlusion,emissive}.png
//!                            material.ron
//! ```
//!
//! Only the *output* (plain PNGs + a RON manifest) ships in the game build; the
//! `.imp` input and the InstaMAT libraries never enter the repo.

pub mod bake;
pub mod bake_output;
pub mod discovery;
pub mod ffi;
pub mod pbr_map;
