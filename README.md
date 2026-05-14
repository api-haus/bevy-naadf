# bevy-naadf

A Bevy **0.19** application with **Solari** realtime raytraced lighting denoised by
**NVIDIA DLSS Ray Reconstruction**, building natively on Linux.

This is the foundation for porting [NAADF](https://github.com/cg-tuwien/NAADF) — a
C#/MonoGame voxel raytracing engine ("Nested Axis-Aligned Distance Fields", CGF 2026) —
to Rust/Bevy and extending it with DLSS Ray Reconstruction. This proof of concept renders
a generic Solari scene so the toolchain (DLSS SDK build, Vulkan ray tracing, the Bevy 0.19
API) is proven before the larger port begins.

## What it does

A self-contained procedural scene — an open box with coloured walls, a few blocks, a
near-mirror metallic sphere, and a bright emissive ceiling slab — lit entirely by Solari's
raytraced global illumination and reflections. Solari's raw output is noisy; DLSS Ray
Reconstruction denoises and upscales it. Press **D** to toggle DLSS-RR and see the
difference directly.

## Requirements

- **NVIDIA RTX GPU** with Vulkan ray tracing (RTX 20-series or newer). DLSS Ray
  Reconstruction is NVIDIA-only. Developed against an RTX 5080, driver 595.71.05.
- **Linux** with a recent NVIDIA driver and the Vulkan loader. DLSS + Solari are
  **Vulkan-only** — no DX12/Metal/GL fallback.
- **Rust** stable (developed with 1.93).
- System packages: `vulkan-headers`, `vulkan-icd-loader`, `clang`, `shaderc`
  (Arch/CachyOS package names; `clang` is needed by `dlss_wgpu`'s `bindgen` build step).

## One-time setup: the DLSS SDK

Bevy's `dlss` feature pulls in the [`dlss_wgpu`](https://github.com/bevyengine/dlss_wgpu)
crate, whose build script needs the NVIDIA DLSS SDK. Clone **v310.5.3** somewhere on your
machine — `git-lfs` must be installed so the `.so` binaries download (not just LFS pointers):

```sh
git clone --branch v310.5.3 --depth 1 https://github.com/NVIDIA/DLSS.git <path>
```

The SDK is covered by NVIDIA's own license (`LICENSE.txt` in that repo) and is **not**
vendored into this repository — clone it yourself.

Then point the build at it via environment variables. Machine-specific paths are kept out
of committed config — copy the template to a gitignored `.envrc` and fill in your paths:

```sh
cp .envrc.example .envrc
$EDITOR .envrc        # set DLSS_SDK and VULKAN_SDK
direnv allow          # direnv loads .envrc automatically; otherwise source it yourself
```

`DLSS_SDK` is read both at build time (by `dlss_wgpu`'s build script) and at runtime (NGX
uses it to locate the DLSS feature libraries), so make sure it is exported in whatever
shell you run `cargo` from.

## Build & run

This repository is a Cargo **workspace** with two member crates under `crates/`:

- **`bevy-naadf`** — the shippable game (this crate; Bevy 0.19 + Solari + DLSS).
- **`bevy-instamat`** — the InstaMAT → Bevy integration: a feature-free baked-material
  loader the game depends on, plus a dev-side offline batch baker behind the `instamat`
  feature (see *InstaMAT material baking* below).

A [`justfile`](justfile) provides the task runner:

```sh
just build           # build the game crate (cargo build -p bevy-naadf)
just run             # run the game     (cargo run   -p bevy-naadf)
just test            # whole-workspace tests
just --list          # all recipes
```

`just run` exports `BEVY_ASSET_ROOT` so Bevy resolves the repo-root `assets/` directory
regardless of which crate's binary Cargo runs; `.cargo/config.toml` also sets it as a
non-`just` safety net, so a bare `cargo run -p bevy-naadf` works too. For a release build,
`cargo run -p bevy-naadf --release`.

The first build compiles all of Bevy and `dlss_wgpu`, so it takes a while. A successful
build confirms the `dlss_wgpu` build script found `DLSS_SDK`, `VULKAN_SDK`, and `clang`.

## InstaMAT material baking (dev-side only)

The `bevy-instamat` crate's optional `instamat` Cargo feature gates a **developer-side**
batch baker, `crates/bevy-instamat/src/bin/instamat_bake.rs`. In one run it scans **all**
InstaMAT `.imp` packages under `assets/materials/` and bakes each into plain PBR texture
files — per-channel PNGs plus a `material.ron` manifest under `assets/materials/<name>/`.
Run it as a pre-build step whenever a `.imp` source changes:

```sh
just bake
# = cargo run -p bevy-instamat --bin instamat_bake --features instamat
```

The baker drives the InstaMAT native runtime through its C-ABI wrapper
(`libInstaMATNativeInterface.so`), `dlopen`ed at runtime — point `INSTAMAT_NATIVE_INTERFACE`
(and optionally `INSTAMAT_STUDIO`) at your own InstaMAT install via the gitignored `.envrc`
(see `.envrc.example`). InstaMAT is **non-commercial / client-side use only** under the
InstaMAT Software License Agreement: the InstaMAT libraries are **never vendored or
committed** to this repository — they are discovered at runtime from your own install. The
`.imp` source packages under `assets/materials/` are committed repo source but are excluded
from the shipped distribution.

**Only the baked *output* ships.** The plain PNGs + `material.ron` under
`assets/materials/<name>/` are committed (they are ordinary texture files, no InstaMAT
content), and the game loads them through stock Bevy asset loading via the feature-free
`bevy_instamat::BakedMaterialPlugin`. The shippable game crate `bevy-naadf` depends on
`bevy-instamat` with the `instamat` feature **off** — so the game build compiles **zero**
InstaMAT / FFI code. The crate boundary makes this structural: the FFI lives entirely in
`bevy-instamat`'s `instamat`-gated modules, which `bevy-naadf` never enables.

### Reference pathtracer

```sh
cargo run --release -- --pathtracer
```

Swaps Solari's realtime lighting for its reference pathtracer, which converges to a clean
ground-truth image over time (no DLSS-RR — it denoises itself by accumulating samples).
Useful for judging whether the realtime + DLSS-RR result is faithful.

## Controls

| Input                  | Action                                              |
| ---------------------- | --------------------------------------------------- |
| `W` `A` `S` `D`        | Move the camera                                     |
| `Shift`                | Move faster                                         |
| Mouse                  | Look around                                         |
| `D`                    | Toggle DLSS Ray Reconstruction on/off (realtime mode) |

The on-screen overlay shows FPS, the active renderer, DLSS-RR state, and per-pass Solari /
DLSS GPU timings.

## Known caveats

- **Expect Vulkan validation errors.** They originate from a bug in the DLSS SDK itself
  (documented in the `dlss_wgpu` README) and are safe to ignore.
- **Solari is experimental.** Some artifacts are expected — e.g. shimmer at world-cache LOD
  transitions, imperfect denoising on curved mirrors.
- **`DLSS is not supported on this system`** in the log means NGX could not find the DLSS
  feature libraries — almost always because `DLSS_SDK` was not set in the environment the
  binary actually ran in. `DLSS_SDK` is read at *runtime*, not just at build time, so run
  via `cargo run` from a shell where `.envrc` is loaded (or otherwise export `DLSS_SDK`).
  `LD_LIBRARY_PATH` does not help here — NGX uses its own search path, seeded from `DLSS_SDK`.

## Project layout

A Cargo workspace; the two member crates live under `crates/`.

| Path                                          | Responsibility                                                       |
| --------------------------------------------- | -------------------------------------------------------------------- |
| `Cargo.toml`                                  | Virtual workspace manifest — `members`, shared dependency versions   |
| `justfile`                                    | Task runner — `bake` / `build` / `run` / `test` / `check-gate`       |
| `crates/bevy-naadf/`                          | The shippable game crate                                             |
| `crates/bevy-naadf/src/main.rs`               | App wiring: plugins, `DlssProjectId`, CLI args, system scheduling     |
| `crates/bevy-naadf/src/scene.rs`              | Procedural scene — meshes, materials, lights, `RaytracingMesh3d`      |
| `crates/bevy-naadf/src/camera.rs`             | Camera spawn (Solari + conditional DLSS-RR) and the runtime `D` toggle |
| `crates/bevy-naadf/src/hud.rs`                | Diagnostics overlay                                                  |
| `crates/bevy-instamat/`                       | InstaMAT → Bevy integration crate                                    |
| `crates/bevy-instamat/src/baked_material.rs`  | Feature-free: `material.ron` loader + `BakedMaterialPlugin`           |
| `crates/bevy-instamat/src/instamat/`          | `instamat`-feature-gated: FFI + bake modules (dev-side only)          |
| `crates/bevy-instamat/src/bin/instamat_bake.rs` | `instamat`-feature-gated: the offline batch baker                  |
| `assets/materials/`                           | `.imp` source packages + committed baked `<name>/` output dirs       |
| `.envrc.example`                              | Template for the gitignored `.envrc` (`DLSS_SDK`, `INSTAMAT_*`, …)    |
| `.cargo/config.toml`                          | `mold` linker config + `BEVY_ASSET_ROOT` — no machine-specific paths |

## Roadmap

1. **(this milestone)** Bevy 0.19 + Solari + DLSS-RR running on Linux. ✅
2. Port NAADF's voxel data structures and AADF compute pipeline to Rust/Bevy.
3. Integrate DLSS Ray Reconstruction into the NAADF renderer as its denoiser.
