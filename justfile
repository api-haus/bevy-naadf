# bevy-naadf workspace — task runner.
# `just` resolves recipes from the repo root; `justfile_directory()` IS the
# workspace root, which is also where `assets/` lives.

# Point Bevy at the repo-root `assets/` dir regardless of which crate's binary
# Cargo runs (Cargo sets CARGO_MANIFEST_DIR per-package, which would otherwise
# make the game look in crates/bevy-naadf/assets/). See design v3.1. This is the
# load-bearing asset-root mechanism; `.cargo/config.toml [env]` is the non-`just`
# safety net.
export BEVY_ASSET_ROOT := justfile_directory()

# Default recipe: list available recipes.
default:
    @just --list

# Offline pre-build step: bake ALL .imp packages under assets/materials/ into
# per-channel PNGs + material.ron. Dev-side only — needs InstaMAT Studio + the
# native-interface wrapper .so (see .envrc.example: INSTAMAT_NATIVE_INTERFACE).
# Run this whenever a .imp source changes; the baked output is committed.
bake:
    cargo run -p bevy-instamat --bin instamat_bake --features instamat

# Build the shippable game crate (default features — ZERO InstaMAT code).
build:
    cargo build -p bevy-naadf

# Run the game (default features). NOT auto-chained to `bake`: baking needs the
# InstaMAT runtime + an authorized machine and is comparatively slow, while the
# baked output is committed — so a normal `just run` uses the committed PNGs.
# Re-bake explicitly with `just bake` after editing a .imp.
run:
    cargo run -p bevy-naadf

# Build the dev-side baker without running it (compile check for the FFI path).
build-baker:
    cargo build -p bevy-instamat --bin instamat_bake --features instamat

# Whole-workspace checks.
test:
    cargo test --workspace --features bevy-instamat/instamat

# The hard gate: the game build must compile zero InstaMAT code.
check-gate:
    cargo build -p bevy-naadf
    @echo "OK: bevy-naadf builds with the instamat feature disabled (structural — separate crate)."
