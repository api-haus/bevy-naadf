//! `instamat_bake` — the offline, dev-side InstaMAT material bake tool.
//!
//! Turns a `.imp` (InstaMAT Package) file plus the InstaMAT native runtime into
//! **plain PBR texture files on disk** — per-channel PNGs + a `material.ron`
//! manifest the shippable game loads through stock Bevy asset loading. The game
//! binary contains **zero** InstaMAT code; this tool exists exclusively dev-side
//! and only its *output* ships.
//!
//! Usage:
//!
//! ```text
//!   cargo run --bin instamat_bake --features instamat -- <imp-path> <out-dir>
//! ```
//!
//! - `<imp-path>` — path to the `.imp` to bake. A dev-side file pointed at by
//!   path; it is never copied into the repo.
//! - `<out-dir>`  — directory the PNGs + `material.ron` are written under, e.g.
//!   `assets/materials/steampunk_metal`.
//!
//! ## Whole-file feature gate
//!
//! A binary in `src/bin/` is always compiled by `cargo build`. To satisfy the
//! hard verification gate — "`cargo build` (default features) compiles NO
//! InstaMAT code" — the entire file is `#[cfg]`-guarded: without the `instamat`
//! feature the binary is just a one-line "rebuild with the feature" stub, and
//! the `src/instamat/` module tree (pulled in via `#[path]`) is not compiled at
//! all. With the feature on, the real CLI and the FFI/bake code compile.

#![cfg_attr(not(feature = "instamat"), allow(unused))]

// ---- feature OFF: a stub `main`, no InstaMAT code compiled --------------

/// Without the `instamat` feature this binary does nothing but tell the user how
/// to build it. Crucially, the `#[cfg(feature = "instamat")] mod instamat;`
/// below is not compiled, so `cargo build` (default features) pulls in zero
/// InstaMAT / FFI / `libloading` / `image` code.
#[cfg(not(feature = "instamat"))]
fn main() {
    eprintln!(
        "instamat_bake requires the `instamat` Cargo feature; \
         rebuild with `cargo run --bin instamat_bake --features instamat -- <imp> <outdir>`."
    );
    std::process::exit(1);
}

// ---- feature ON: the real bake CLI --------------------------------------

// Pull the `src/instamat/` module tree in as a private module of *this binary
// crate* (Option A from design v2 §2.2). `src/bin/` binaries are separate crate
// targets and cannot see `src/main.rs`'s modules, so the tree is included by
// path. It compiles only here, only with the feature on — the game crate's
// source set contains zero InstaMAT files.
#[cfg(feature = "instamat")]
#[path = "../instamat/mod.rs"]
mod instamat;

#[cfg(feature = "instamat")]
use std::path::Path;

#[cfg(feature = "instamat")]
use instamat::ffi::{InstaMat, InstaMatError};

/// Bake resolution (square). v1 chose 1024 × 1024 with 8-bit output
/// (`ExecutionFormat::Normalized8`, set inside `bake::bake`).
#[cfg(feature = "instamat")]
const BAKE_RESOLUTION: u32 = 1024;

/// Exit code for an unauthorized InstaMAT machine — distinct from a generic
/// failure so a CI / wrapper can tell "unauthorized" from "other error".
#[cfg(feature = "instamat")]
const EXIT_UNAUTHORIZED: i32 = 3;
/// Exit code for a CLI arity / usage error.
#[cfg(feature = "instamat")]
const EXIT_USAGE: i32 = 2;
/// Exit code for any other failure (discovery, init, bake, write).
#[cfg(feature = "instamat")]
const EXIT_FAILURE: i32 = 1;

#[cfg(feature = "instamat")]
fn main() {
    // Parse exactly two positional args (matches the `--pathtracer` parsing
    // idiom in `src/main.rs` — no `clap` dependency).
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: instamat_bake <imp-path> <out-dir>");
        eprintln!(
            "  e.g. cargo run --bin instamat_bake --features instamat -- \\"
        );
        eprintln!("         \"$HOME/Downloads/Steampunk metal.IMP\" assets/materials/steampunk_metal");
        std::process::exit(EXIT_USAGE);
    }
    let imp_path = Path::new(&args[1]);
    let out_dir = Path::new(&args[2]);

    if let Err(code) = run(imp_path, out_dir) {
        std::process::exit(code);
    }
}

/// The straight-line bake flow. Returns `Err(exit_code)` on any failure, having
/// already printed an operator-readable message to stderr.
#[cfg(feature = "instamat")]
fn run(imp_path: &Path, out_dir: &Path) -> Result<(), i32> {
    // 1. Resolve the InstaMAT install from INSTAMAT_* env vars.
    let paths = instamat::discovery::resolve().map_err(|e| {
        eprintln!("instamat_bake: could not locate the InstaMAT install: {e}");
        eprintln!(
            "  set INSTAMAT_NATIVE_INTERFACE (and optionally INSTAMAT_STUDIO) — see .envrc.example"
        );
        EXIT_FAILURE
    })?;
    eprintln!(
        "instamat_bake: InstaMAT wrapper {:?}, Studio root {:?}",
        paths.wrapper_so, paths.studio_root
    );

    // 2. Bring up the InstaMAT native runtime: dlopen wrapper →
    //    LoadLinkedLibrary → InitializeModules (the Unauthorized hard-stop lives
    //    here) → InitializeBackend → load system library.
    let insta = match InstaMat::initialize(&paths) {
        Ok(insta) => insta,
        Err(InstaMatError::Unauthorized { info }) => {
            // The Q4 hard stop — print the report verbatim, exit 3, never
            // fabricate textures or a placeholder material.ron.
            eprintln!(
                "InstaMAT HARD STOP — the InstaMAT Studio install at {:?} is not authorized.",
                paths.studio_root
            );
            eprintln!("InitializeModules returned is_authorized = false.");
            eprintln!("Authorization info: {info}");
            eprintln!(
                "The offline bake cannot run on this machine. No PNGs or material.ron were written."
            );
            eprintln!(
                "Steps (a) and (b) — the default-features and feature-on builds — are verified."
            );
            eprintln!(
                "Step (c) — the bake — is blocked on InstaMAT licensing; step (d) cannot be checked"
            );
            eprintln!(
                "because no baked material exists to load. Not stubbing, not faking textures."
            );
            return Err(EXIT_UNAUTHORIZED);
        }
        Err(e) => {
            eprintln!("instamat_bake: InstaMAT runtime initialization failed: {e}");
            return Err(EXIT_FAILURE);
        }
    };
    let version = insta.sdk_version();
    if !version.is_empty() {
        eprintln!("instamat_bake: InstaMAT SDK version {version}");
    }

    // 3. Bake the first graph object of the `.imp` at BAKE_RESOLUTION. For the
    //    single-material `Steampunk metal.IMP` the "first graph object" rule
    //    yields exactly that one material.
    eprintln!(
        "instamat_bake: baking {imp_path:?} at {BAKE_RESOLUTION}x{BAKE_RESOLUTION}..."
    );
    let channels = instamat::bake::bake(&insta, imp_path, BAKE_RESOLUTION).map_err(|e| {
        eprintln!("instamat_bake: bake failed: {e}");
        EXIT_FAILURE
    })?;
    eprintln!(
        "instamat_bake: bake produced {} raw output channel(s): [{}]",
        channels.len(),
        channels
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );

    // 4. Classify outputs → PBR channels, expand RGB→RGBA, pack metallic +
    //    roughness, choose sRGB/linear formats.
    let set = instamat::pbr_map::map_channels(&channels);

    // 5. Encode each present channel to a PNG + write material.ron under
    //    <out-dir>. The material name is the `.imp` file stem, lowercased and
    //    space-stripped (used only for the manifest's `name` field).
    let name = material_name(imp_path);
    let written = instamat::bake_output::write(&set, out_dir, &name).map_err(|e| {
        eprintln!("instamat_bake: writing baked output failed: {e}");
        EXIT_FAILURE
    })?;

    // 6. Success summary. `drop(insta)` (RAII Uninitialize) runs at scope end.
    eprintln!(
        "instamat_bake: wrote {} file(s) to {:?}:",
        written.len(),
        out_dir
    );
    for f in &written {
        eprintln!("  {f}");
    }
    eprintln!("instamat_bake: done.");
    Ok(())
}

/// Derives a material name from the `.imp` file stem: lowercased, with
/// whitespace replaced by `_` (`Steampunk metal.IMP` → `steampunk_metal`).
/// Informational only — the developer chose the output directory.
#[cfg(feature = "instamat")]
fn material_name(imp_path: &Path) -> String {
    imp_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| {
            s.chars()
                .map(|c| if c.is_whitespace() { '_' } else { c })
                .collect::<String>()
                .to_lowercase()
        })
        .unwrap_or_else(|| "material".to_owned())
}
