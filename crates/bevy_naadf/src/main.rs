//! bevy-naadf — Bevy 0.19 port of the NAADF voxel renderer (production binary).
//!
//! Thin shim over [`bevy_naadf::build_app_with_args`]: all the app wiring lives
//! in `src/lib.rs` so this production binary and the e2e render-test binary
//! (`src/bin/e2e_render.rs`) build the *same* app
//! (`docs/orchestrate/naadf-bevy-port/e2e-render-test.md` §9, §11 step 1).
//!
//! ## C#-faithful world initialisation
//!
//! The production binary always boots into a fixed `(4096, 512, 4096)`-voxel
//! world (= `(256, 32, 256)` chunks) and either embeds the small primitive
//! test scene at the world origin (no `--vox`) or auto-tiles a loaded `.vox`
//! file across the XZ plane (`--vox <path>`). Both paths mirror C#
//! `WorldHandler.Initialize` (`World/WorldHandler.cs:29-35`) +
//! `generatorModel.fx:16-52`'s `voxelPos % modelSize` tiling with `Y > 0` left
//! empty. The world is editable everywhere — empty cells included — exactly
//! the way C# behaves when `Content/oasis.cvox` is missing.
//!
//! ## CLI flags
//!
//! - `--vox <path>` — load a voxel file at startup. The file format is
//!   auto-detected from the first 4 magic bytes (see
//!   `voxel/voxel_dispatch.rs`): MagicaVoxel `.vox` (`"VOX "`) or NAADF
//!   `.cvox` (`"PK\x03\x04"` ZIP local file header). The flag name + path
//!   shape stay unchanged for source-stability; the parser routing happens
//!   on file content, not the path extension. The model is auto-tiled into
//!   the fixed `(256, 32, 256)`-chunk world (matches C# `generatorModel.fx`);
//!   load failures log + fall back to the embedded primitive scene. Minimal
//!   `std::env::args` parsing — no `clap`.
//! - `--streaming` — install the `GridPreset::ProceduralStreaming` preset
//!   (streaming-v2 Phase 3d-tail). Mutually exclusive with `--vox`. The
//!   following sub-flags are independently optional and parse as
//!   `<flag> <value>` pairs (no equals form, mirror of `--vox`):
//!     * `--noise-preset <u32>` (default `0`)
//!     * `--noise-seed <i32>` (default `42`)
//!     * `--sea-level <f32>` (default `256.0`)
//!     * `--terrain-amplitude <f32>` (default `64.0`)
//!     * `--vram-budget-mib <u32>` (default `4096`)
//!     * `--max-segments-per-frame <u32>` (default `4`)
//!   These knobs already exist on `AppArgs`; the new parsing wires argv to
//!   the runtime knobs that `install_procedural_streaming_world` consumes.

use bevy::prelude::AppExit;
use bevy_naadf::{build_app_with_args, AppArgs, AppConfig, GridPreset};

fn main() -> AppExit {
    // vox-gpu-rewrite Stage 2 consolidation (2026-05-18): the production
    // binary and every e2e gate route through the SAME C#-faithful fixed-
    // size world install path. `AppArgs::fixed_world_size` is gone; there's
    // no per-binary divergence to configure.
    let mut args = AppArgs::default();

    let argv: Vec<String> = std::env::args().skip(1).collect();

    let has_streaming = argv.iter().any(|a| a == "--streaming");
    let vox_idx = argv.iter().position(|a| a == "--vox");

    // streaming-v2 3d-tail: --streaming and --vox are mutually exclusive.
    if has_streaming && vox_idx.is_some() {
        eprintln!(
            "error: --streaming and --vox are mutually exclusive (the streaming \
             preset installs a procedural world; --vox loads a static voxel file)"
        );
        return AppExit::error();
    }

    if let Some(idx) = vox_idx {
        if let Some(path) = argv.get(idx + 1) {
            args.grid_preset = GridPreset::Vox {
                path: std::path::PathBuf::from(path),
            };
        } else {
            eprintln!("error: --vox flag requires a path argument");
            return AppExit::error();
        }
    }

    // streaming-v2 3d-tail: streaming preset sub-flag parsing. Each flag is
    // optional + orthogonal; values are parsed with the same shape as `--vox`
    // (next-argv lookup, error on missing value, error on parse failure).
    if let Err(e) = parse_streaming_knob_u32(&argv, "--noise-preset", &mut args.noise_preset) {
        eprintln!("{e}");
        return AppExit::error();
    }
    if let Err(e) = parse_streaming_knob_i32(&argv, "--noise-seed", &mut args.noise_seed) {
        eprintln!("{e}");
        return AppExit::error();
    }
    if let Err(e) = parse_streaming_knob_f32(&argv, "--sea-level", &mut args.sea_level) {
        eprintln!("{e}");
        return AppExit::error();
    }
    if let Err(e) =
        parse_streaming_knob_f32(&argv, "--terrain-amplitude", &mut args.terrain_amplitude)
    {
        eprintln!("{e}");
        return AppExit::error();
    }
    if let Err(e) = parse_streaming_knob_u32(&argv, "--vram-budget-mib", &mut args.vram_budget_mib)
    {
        eprintln!("{e}");
        return AppExit::error();
    }
    if let Err(e) = parse_streaming_knob_u32(
        &argv,
        "--max-segments-per-frame",
        &mut args.max_segments_per_frame,
    ) {
        eprintln!("{e}");
        return AppExit::error();
    }

    if has_streaming {
        // Override AFTER the knob parsing so the runtime knobs already-on-AppArgs
        // (noise_preset, noise_seed) are picked up by ProceduralStreaming's
        // payload fields.
        args.grid_preset = GridPreset::ProceduralStreaming {
            noise_preset: args.noise_preset,
            seed: args.noise_seed,
        };
    }

    build_app_with_args(AppConfig::windowed(), args).run()
}

/// Parse a streaming knob argv pair `<flag> <u32>`. Returns `Err(msg)` if the
/// value is missing or fails to parse. Mirrors `--vox` argv shape.
fn parse_streaming_knob_u32(
    argv: &[String],
    flag: &str,
    dst: &mut u32,
) -> Result<(), String> {
    if let Some(idx) = argv.iter().position(|a| a == flag) {
        let val_str = argv.get(idx + 1).ok_or_else(|| {
            format!("error: {flag} flag requires a u32 value")
        })?;
        *dst = val_str.parse::<u32>().map_err(|e| {
            format!("error: {flag} value '{val_str}' is not a valid u32: {e}")
        })?;
    }
    Ok(())
}

/// Parse a streaming knob argv pair `<flag> <i32>`.
fn parse_streaming_knob_i32(
    argv: &[String],
    flag: &str,
    dst: &mut i32,
) -> Result<(), String> {
    if let Some(idx) = argv.iter().position(|a| a == flag) {
        let val_str = argv.get(idx + 1).ok_or_else(|| {
            format!("error: {flag} flag requires an i32 value")
        })?;
        *dst = val_str.parse::<i32>().map_err(|e| {
            format!("error: {flag} value '{val_str}' is not a valid i32: {e}")
        })?;
    }
    Ok(())
}

/// Parse a streaming knob argv pair `<flag> <f32>`.
fn parse_streaming_knob_f32(
    argv: &[String],
    flag: &str,
    dst: &mut f32,
) -> Result<(), String> {
    if let Some(idx) = argv.iter().position(|a| a == flag) {
        let val_str = argv.get(idx + 1).ok_or_else(|| {
            format!("error: {flag} flag requires an f32 value")
        })?;
        *dst = val_str.parse::<f32>().map_err(|e| {
            format!("error: {flag} value '{val_str}' is not a valid f32: {e}")
        })?;
    }
    Ok(())
}
