# Farlands precision fix — consolidated agent context

You have no memory of the parent conversation. This file plus `00-reuse-audit.md` is everything you need. Read both end-to-end before doing anything.

## Worktree (operate here, absolute path)
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`

Branch `feat/streaming-world`. Confirm HEAD with `git -C /mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world log --oneline -3` before starting.

## Goal (verbatim)

In `bevy-naadf` streaming-world, the user walked far from the origin under the `procedural-streaming` preset and observed that voxels become visibly **2× coarser** at distance — and crucially, **they never return to fine size**, even after walking back toward `(0, 0, 0)`. Fix the underlying cause.

The leading hypothesis (orchestrator says: scrutinize, don't accept on faith): world-voxel coordinates are computed in `i32` at `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:96-105`, then cast to `f32` for FNL noise sampling. `f32` has a 24-bit mantissa, so consecutive integers stop being representable past `|coord| ≥ 2^23 = 8,388,608` — every other integer aliases, voxel grid effectively doubles. The "never returns" half is presumed to resolve as a side-effect: with the precision fix, slots near origin re-admit with small seg_origin and sample noise correctly.

## User-decided scope and constraints

- **Precision-only fix at the cast site.** Do NOT touch the residency/eviction path. The "never returns" symptom is presumed downstream; if after the fix you have direct code-grounded evidence that the residency layer ALSO caches stale noise across re-admission, surface it in the self-review with line refs, but do NOT fix it in this dispatch (user explicitly capped scope).
- **No new e2e gate.** A large-coordinate system is planned that supersedes this code path. Don't scaffold gates.
- **Verification surface:** `cargo build --workspace` + `cargo test --workspace --lib`. The user does the live visual check on `cargo run --release --bin bevy-naadf -- --grid-preset procedural-streaming` — do NOT run that yourself (per `/mnt/archive4/DEV/bevy-naadf/CLAUDE.md`).

## What the audit already established (READ `00-reuse-audit.md` for the full table)

1. **FNL floors inputs to int-grid hashing internally** via `fnl_fast_floor` (`noise_fastnoiselite.wgsl:420-426`). All concrete noise functions (`fnl_single_perlin_3d:974-976`, `fnl_single_value_3d:1013-1015`, `fnl_single_value_cubic_3d:1044-1046`, OpenSimplex variants at 691-693) immediately call `fnl_fast_floor(x)` to get `x0_int: i32`, then hash on the int grid (`x0_int * PRIME_X`). The fractional residual is used only for gradient interpolation, NOT for hashing. **Consequence:** precision loss is at the i32→f32 cast site only; it is NOT amplified across FNL's internal pipeline. Once you get a correct integer grid coord into FNL's hashing, the rest is fine.

2. **`NoiseTerrainParams` already carries `seg_origin_in_voxels_{x,y,z}: i32`** (`crates/bevy_naadf/src/streaming/noise_dispatch.rs:116` + `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:31`). The shader currently computes `world_x_i = seg_origin_in_voxels_x + i32(local_offset_x)`, then `f32(world_x_i)` — the cast is the bug.

3. **All other shaders are clean** — `bounds_calc.wgsl`, `chunk_calc.wgsl`, `world_change.wgsl` do not sample FNL noise; they consume `noise_terrain.wgsl`'s output. No analogous bug surface.

4. **`build_noise_terrain_params`** (`noise_dispatch.rs:737`) is the single constructor for the uniform; it has two call sites (`mod.rs:2987` and `mod.rs:3255`). If you add a field, you change one builder and the struct/shader; the call sites cascade for free.

5. The CPU side is clean — all Rust paths keep coords in `IVec3`. The lossy cast is GPU-side only.

## CRITICAL gotcha the audit missed (orchestrator flag)

The audit's "Top reuse recommendation" said:

> The minimal correct fix is to instead pass `f32(i32(local_offset_x))` (the local voxel offset, capped in `[0, SEGMENT_VOXELS) = [0, 256)`) as the FNL `x` argument

**That is wrong as stated.** If you feed FNL only `f32(local_offset)`, every segment samples noise at coords `[0, 256)` regardless of its world position — noise tiles identically across every segment, and you get a Minecraft-bricks pattern instead of farlands. The seg_origin's contribution to the absolute-world noise hash must survive somehow.

The fix must preserve **noise identity per absolute world position**. Two viable shapes (your design must pick one and defend it in `## Decisions & rejected alternatives`):

### Shape A — Precompute frequency-scaled origin on CPU, decompose into integer grid offset + small fractional remainder, bypass FNL's lossy float-side floor for the origin part

Idea: FNL effectively does `i32(floor(x * frequency))` to extract the hash-grid coord. So:

```
x_hash_grid = floor((seg_origin + local) * frequency)
            = floor(seg_origin * frequency + local * frequency)
```

If we precompute on the CPU side (using `f64`):

```rust
// Rust, CPU side, builder:
let seg_freq_full: f64 = seg_origin_x as f64 * frequency as f64;
let seg_freq_int: i32 = seg_freq_full.floor() as i32;
let seg_freq_frac: f32 = (seg_freq_full - seg_freq_int as f64) as f32; // in [0, 1)
```

Then on the GPU, replace FNL's `floor((seg+local) * freq)` with:

```wgsl
let local_f = f32(i32(local_offset_x)); // small, exact
let grid_frac = local_f * frequency + seg_freq_frac; // small, no precision loss
let grid_int = i32(floor(grid_frac)) + seg_freq_int; // exact integer grid coord
let xd0 = (grid_frac - floor(grid_frac)) - 0.5; // or whatever FNL uses for the residual
// then call hashing with grid_int, gradient interpolation with xd0/etc.
```

**Issue:** this requires modifying FNL's internal grid-extraction OR inlining the noise functions outside FNL. Trace where this lands — if FNL has a hot inner loop, you may have to fork it or write a wrapper that does the grid-extract externally and passes pre-computed `xd0/grid_int` into a lower-level FNL routine.

Inspect `fnl_get_noise_3d` and the concrete `fnl_single_*_3d` functions to see if there's a natural seam to inject the grid coord, OR whether a small specialised entry point is cleaner. Look at the actual FNL noise type used by `--noise-preset 0 = SimpleTerrain` first — that's the only variant we strictly need to fix.

### Shape B — Smaller-scope fix: shader-only origin rebasing via the integer part of (seg_origin · freq)

If Shape A is too invasive, a smaller fix: keep using FNL unmodified, but feed it a **rebased** input that has no large absolute component. Concretely, on the CPU:

```rust
// freq is small (e.g. 0.01); seg_origin * freq is the noise-grid coord
let seg_origin_grid_int_x: i32 = (seg_origin_x as f64 * frequency as f64).floor() as i32;
let seg_origin_residual_x: f32 = ((seg_origin_x as f64 * frequency as f64) - seg_origin_grid_int_x as f64) as f32;
```

Pass both to the GPU. The shader feeds FNL:

```wgsl
let noise_x = seg_origin_residual_x / frequency + f32(i32(local_offset_x)); // [0, 1/freq + 256), small
```

This means FNL sees a small float input, floors it to an int near 0, and hashes with `x0_int * PRIME_X`. To get the absolute noise identity back, you'd need to OFFSET the hash result by `seg_origin_grid_int_x * PRIME_X` somehow — which again means cracking FNL open.

Shape B reduces to Shape A in the end. The crucial question: where do you inject `seg_origin_grid_int * PRIME_X` into FNL's hash? Likely you must implement a wrapper function in `noise_terrain.wgsl` that calls FNL's primitives with an offset, OR clone the relevant FNL `fnl_single_*_3d` function into noise_terrain.wgsl with the offset added.

### Sanity check before committing to a fix shape

For ANY fix you propose, write a single test mentally:
- Sample noise at absolute world coord `(123456, 0, 0)` with seg_origin `(0, 0, 0)` and local `(123456, 0, 0)` (if it fits).
- Sample noise at the same absolute coord with seg_origin `(123000, 0, 0)` and local `(456, 0, 0)`.
- Both calls must produce the SAME noise value. If your fix breaks this invariant, you've broken noise identity per absolute position.

Now sample at:
- Absolute coord `(10_000_000, 0, 0)` with seg_origin `(10_000_000, 0, 0)` and local `(0, 0, 0)`.

The fix must give a meaningful noise value here (not the aliased / coarse value the bug produces). Compare it mentally against `(10_000_001, 0, 0)`: the values should be different (or at least, FNL's hash at adjacent grid points should differ).

## Required reading order

Read these IN ORDER, in full, before drafting the design section. No skimming the WGSL.

1. `docs/orchestrate/farlands-precision/00-reuse-audit.md` (this directory; the audit's full table is load-bearing).
2. `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl` (full, ~112 lines). Lines 96-105 are the bug; 58-65 is `classify_voxel`; lines 31-50 is the `NoiseTerrainParams` uniform layout.
3. `crates/bevy_naadf/src/assets/shaders/noise_fastnoiselite.wgsl` — the entry `fnl_get_noise_3d` (line ~1470) AND the specific single-noise function that `--noise-preset 0 = SimpleTerrain` ends up calling. Inspect the noise-preset → fnl-state mapping in `crates/bevy_naadf/src/streaming/noise_dispatch.rs` to identify which `fnl_single_*_3d` is invoked. Read that single function end-to-end (the audit identified `fnl_single_perlin_3d` (974), `fnl_single_value_3d` (1013), `fnl_single_value_cubic_3d` (1044) as candidates; pin down which one for the active preset). This is load-bearing because the fix may require either cloning that function with an offset or finding a seam to inject the integer grid coord.
4. `crates/bevy_naadf/src/streaming/noise_dispatch.rs` — full file. Focus on `NoiseTerrainParams` definition (~line 116), `build_noise_terrain_params` (~line 737), `extract_streaming_state` (~line 465). Confirm uniform layout, the call sites at `mod.rs:2987` and `mod.rs:3255`, and what `noise_state` carries (frequency in particular).
5. (Reference, do not modify) `crates/bevy_naadf/src/camera/position_split.rs` — the codebase's existing int+frac split pattern. The CPU-side decomposition you do for the seg_origin·freq pair should follow this idiom.

## Decisions inherited from Q&A

| Q | Choice |
|---|---|
| Fix scope | **Precision-only at cast site.** Do NOT touch residency/eviction. |
| Execution mode | Consolidated single-pass. |
| New e2e gate? | **No.** Verification = `cargo build` + `cargo test --workspace --lib`. |

## Forbidden moves

- **NO `cargo run --bin bevy-naadf`** as a verification step. The user does the live visual check. (`/mnt/archive4/DEV/bevy-naadf/CLAUDE.md` — binding.)
- **NO touching `residency.rs`, `compute_window_delta`, or eviction logic.** Out of scope.
- **NO new e2e gate.** Out of scope. Do not edit anything under `crates/bevy_naadf/src/e2e/` or `crates/bevy_naadf/src/bin/e2e_render.rs` unless the noise-oracle test needs widening (allowed iff the addition is a pure Rust unit/integration test, not a render gate).
- **NO `f32(seg_origin + local)`-style cast surviving in the FNL input pipeline.** That is exactly the bug.
- **NO fix that breaks the noise-identity invariant**: same absolute world coord must produce same noise value regardless of how it's decomposed into (seg_origin, local). Verify mentally before committing to a shape.
- **NO multi-pass refactor or "while I'm here" cleanup** of `noise_dispatch.rs` or related code. Tightest possible diff.
- **NO speculative `f64` propagation in the WGSL.** WGSL doesn't have f64 in our target adapters. CPU side can use `f64` for the precompute; GPU is f32 only.
- **NO `cargo check` as a substitute for `cargo build --workspace`.** Build the workspace; tests will not run against half-built binaries.

## Deliverable (Write to disk)

Append to `docs/orchestrate/farlands-precision/05-consolidated-log.md`, in this order, AS YOU GO (flush each section before starting the next so the work survives if you crash):

1. `## Design (<ISO date>)` — chosen fix shape (A or B from §"CRITICAL gotcha"), data-flow change end-to-end (CPU precompute → uniform field → WGSL → FNL call), and the file:line touch list.
2. `## Decisions & rejected alternatives` — at minimum: why your shape, what you rejected, why. INCLUDE: noise-identity sanity check passed (the two-call mental test from §"CRITICAL gotcha"). This section is load-bearing trace; do not skip.
3. `## Assumptions made` — what you assumed about FNL's hash semantics, frequency values, adapter f64 support, etc.
4. `## Independent review` — adversarial self-review of your own design and the existing code you're about to touch. Specifically check: (a) noise identity invariant, (b) the `--noise-preset 0` actually uses the FNL variant you fixed, (c) all other noise presets (if any) either don't hit the same path or are also covered, (d) the uniform layout change (if any) doesn't break struct alignment (`StreamingExtractRender` + `naga` strict layout), (e) the CPU precompute doesn't itself lose precision. Rate residual risk. If ANY item is high-risk (e.g. you found a second presets path that wasn't covered, or struct alignment is uncertain), recommend a follow-up `delegate-reviewer` dispatch rather than self-certifying.
5. `## Implementation log` — what you changed by file (`file:line` for each touched site), verification commands run + their outcome (compile output / test results, abbreviated to pass/fail + diagnostic line). Mention any noise-oracle test updates if you extended `build_test_plan` to cover large-coord cases (this is OPTIONAL — only do it if you can verify the new oracle case passes; do not add a failing or skipped test).

## Hard rules

- Required first action: Read `00-reuse-audit.md` and this file end-to-end. Then read `noise_terrain.wgsl` + the relevant `fnl_single_*_3d` in `noise_fastnoiselite.wgsl` IN FULL before drafting design.
- Required last action: ensure all five log sections are written to `05-consolidated-log.md` BEFORE returning. Agent return text is for status only.
- One smoke per failing command (per `subagent-gpu-app-verification-loop` memory). If `cargo build --workspace` fails: read the error, fix once, retry once. Still failing → stop, write the failure to the impl log, escalate in your return.
- All edits via the Edit/Write tool. Verify file paths with Read or Grep before editing.
- The verification gates are `cargo build --workspace` and `cargo test --workspace --lib` — both must pass before declaring done. Wrap with `timeout 600s` to fail-fast.
- Return: one-line status with the SHA of the change set you would commit (or `unstaged`) + which sections of `05-consolidated-log.md` you wrote. Do not summarize the diff.
