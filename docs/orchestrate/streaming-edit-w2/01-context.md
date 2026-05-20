# streaming-edit-w2 — canonical context bundle

**Every non-review agent in this orchestration reads this file FIRST, in
full, before any other action.** This file is self-contained: it inlines the
goal, the constraints, the audit findings, the required reading, the
forbidden moves, and the user's architectural decisions. Do not assume any
knowledge from the parent conversation.

This is a significant task in computer graphics — be vigilant; verify every
file:line reference with Read/Grep before citing it. Prior orchestrations in
this codebase have caught architect / design agents inventing line numbers
under adaptive-thinking failure modes. Do not repeat that.

---

## 1. Restated goal (verbatim from user handoff)

Investigate and fix the W2 streaming-edit-path regression that surfaced as a
side-note from the R26 page-table impl
(`docs/orchestrate/farlands-precision/27-impl-pagetable.md` § "Side notes"
items #5 and #6): the CPU edit-dispatch path produces *cursor-based* GPU
buffer addresses, but the post-R26 renderer reads from *block-position-indexed
spatial* addresses
(`chunk_idx * 64 + block_pos_flat` for blocks;
`chunk_idx * 64 + block_pos_flat * 32 + voxel_pair` for voxels).
On streaming presets, edits write to addresses the renderer doesn't read —
edits appear to have no visible effect.

Symptom is **unverified** by anyone running the binary; the side-note came
from a post-impl GPU-buffer-write audit, not from a fix attempt. **The first
substantive dispatch must empirically reproduce the symptom before
diagnosing.** If the symptom doesn't reproduce as the side-note describes,
say so and STOP — there may be no bug to fix.

In addition to fixing the symptom, the orchestration delivers a new e2e
regression gate that exercises edits on the streaming preset (the existing
`farlands-walkback` gate covers walk-back identity but not edits — that
gap is what hid this regression and would hide future ones).

The existing `farlands-walkback` SSIM gate must continue to produce 7/7
hard-required PASS across three consecutive runs after the W2 fix lands.
**Any regression of `farlands-walkback` from 7/7 PASS is a fix that's not
yet complete.**

---

## 2. User Q&A decisions (2026-05-20, load-bearing)

### Q1 — Scope of W2 fix

**User selected: Deeper — include CPU mirror layout.**

The fix migrates both:
- **The CPU change-pointer math** to produce R26 spatial addresses
  (`chunk_idx * 64 + block_pos_flat` for blocks; `chunk_idx * 64 +
  block_pos_flat * 32 + voxel_pair` for voxels). This is the explicit
  symptom from the side-note.
- **The CPU mirror layout** (`voxels_cpu` / `blocks_cpu` in
  `world/data.rs`) so the editor's mouse-pick `ray_traversal`
  (`world/data.rs:429`) remains coherent with the GPU's view on streaming.

The audit's `00-reuse-audit.md` § 6 first bullet flagged the CPU mirror as
potentially the deeper foundational problem that side-note #5 only partly
captured: under R26 streaming, the renderer reads at `slot * 4096 + ...`
spatial addresses, but the CPU mirror is flat append-only; the slot binding
changes as the camera moves. Even after fixing change-pointer math, the
CPU mirror `blocks_cpu[spatial_addr]` won't contain the right block under
streaming. The editor mouse-pick (which uses `ray_traversal` against the
CPU mirror) will hit the wrong voxel on streaming. The user's decision
expands scope to address this.

This affects:
- `world/data.rs` representation of `voxels_cpu` / `blocks_cpu`.
- `populate_cpu_mirror_from_gpu_producer` at
  `crates/bevy_naadf/src/render/construction/mod.rs:997…` — the per-frame
  GPU→CPU dump that copies slot-indexed GPU buffers into the flat CPU
  layout. Under the deeper scope, this either changes layout to mirror
  the GPU exactly, or does a slot→spatial re-layout copy, or goes away
  (CPU does its own spatial math via the indirection table).
- Any CPU readers of `voxels_cpu` / `blocks_cpu` — most importantly
  `ray_traversal` at `world/data.rs:429` and the `aadf::edit::apply_*_edit_cpu`
  mirror writers.

### Q2 — Verification metric for the new edit-gate

**User selected: Content-decode of GPU buffers (analytical).**

The new edit-gate:
1. Boots the streaming preset.
2. Waits for cold-start drain (≥128 frames; mirror `farlands_walkback` /
   `streaming_aadf_parity` cold-start pattern).
3. Applies a known edit (sphere or cube brush) at a known world-space coord
   visible from the streaming-walk camera.
4. Render-world readback of `WorldGpu::blocks` and `WorldGpu::voxels`
   (extend `streaming_aadf_parity.rs:155-279`'s `render_world_chunks_readback`
   pattern — add `BLOCKS_SNAPSHOT` + `VOXELS_SNAPSHOT` latches alongside
   the existing `CHUNKS_SNAPSHOT` + `INDIRECTION_SNAPSHOT` mutexes).
5. CPU-side decode of the spatial address at the brush's coord, using the
   `chunk_idx_via_indirection` pattern at `streaming_aadf_parity.rs:321-338`
   (this CPU decoder already mirrors `streaming_chunk_index_wc` 1:1).
6. Assert the GPU bytes at the decoded spatial address match the brush's
   intent (e.g., for a placement brush: assert the block at the spatial
   address is the placed block content; for an erase brush: assert the
   block has been zeroed / set to UNIFORM_EMPTY).

The gate is **deterministic and analytical** — no SSIM threshold, no
visual user-verification of pixel captures. The e2e-gate authoring
discipline's user-verification step is reduced to: user confirms the
decoded bytes are what the brush intended to write. Captures (PNGs) may
still be produced as a side-effect for diagnostic purposes, but they are
NOT the load-bearing assertion.

---

## 3. Reuse audit summary

Full audit at `docs/orchestrate/streaming-edit-w2/00-reuse-audit.md`. Top
findings:

| Reuse | Path | Use |
|---|---|---|
| R26 SSoT consts | `crates/bevy_naadf/src/lib.rs:286-316` | The change-pointer formula uses `BLOCKS_PER_CHUNK=64`, `VOXEL_U32S_PER_BLOCK=32`, `CHUNKS_PER_SLOT=4096`, `VOXEL_U32S_PER_CHUNK_BUDGETED=64`, `MIXED_BLOCKS_PER_CHUNK_BUDGETED=2`. SSoT already published; **do not re-declare**. |
| `flatten_index` Rust mirror — MISSING | n/a (gap) | WGSL has `flatten_index(pos, stride_y, stride_z) = pos.z*stride_z + pos.y*stride_y + pos.x` at `common.wgsl:32-34`; **no Rust equivalent exists**; ≥5 sites currently inline the formula. **Add** `pub const fn flatten_index_u32(pos: [u32;3], stride_y: u32, stride_z: u32) -> u32` next to the R26 consts in `lib.rs`. Then use everywhere a flat index is computed. |
| `WindowedSlotMap` CPU API | `crates/bevy_naadf/src/streaming/windowed_slot_map.rs:144-211, 456-471` | `lookup_slot(WorldSegmentPos) -> Option<SlotIndex>`, `local_of(world_seg) -> IVec3`, `is_in_window(world_seg) -> bool`, `pack(local_xyz) -> u32`, `indirection_buffer() -> &[u32]`. The CPU-side authoritative source for `(world_seg, chunk_in_seg) -> slot * 4096 + chunk_in_seg_idx`. |
| CPU spatial-address decoder | `crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:321-338` (`chunk_idx_via_indirection`) | Already implements the slot-indexed flat address mirror of `streaming_chunk_index_wc` on the CPU. Either lift to a shared module (`streaming/`?) for use by the W2 CPU fix AND the new edit-gate, or duplicate the same algorithm in a new helper. Prefer lifting. |
| WGSL spatial-address site (renderer truth) | `crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl:307-365`; address derivation lines 346 (block) and 358-363 (voxel) | The renderer's truth. CPU change-pointer math must mirror this exactly. |
| `world_change.wgsl` GPU writer | `crates/bevy_naadf/src/assets/shaders/world_change.wgsl:489-510, 523-562, 575-627, 143-169` | **Already R26-clean.** Writes verbatim to CPU-supplied pointer. Confirmed by impl-log side-note #6. The fix is entirely CPU-side; the shader needs zero changes. |
| Production batch entry point | `crates/bevy_naadf/src/world/data.rs:721-1080` (`set_voxels_batch`) | Production hot path used by `editor/tools.rs:160, 222, 285`. Allocates voxel pointers via `block_hashing.add_block` → `voxels_cpu.len() as u32` (cursor). Block pointer at `data.rs:999-1006` is `self.blocks_cpu.len() as u32` (cursor). Both must become spatial-address-derived. |
| Diagnostic-path entry point | `crates/bevy_naadf/src/world/data.rs:235-398` (`set_voxel`) | Single-voxel diagnostic; passes `voxels_cpu.len() as u32` + `blocks_cpu.len() as u32` to `aadf::edit::process_edit_batch` at `data.rs:277-284`. Used by `--edit-mode` validator. |
| `process_edit_batch` | `crates/bevy_naadf/src/aadf/edit.rs:250-338` (NB: side-note #5 cites 237-258 — drift of ~13 lines; the actual body is 250-338) | Takes `voxel_cursor: u32, block_cursor: u32` and writes `voxel_ptr = v_cursor; v_cursor += 32` (lines 300-301), `block_ptr = b_cursor; b_cursor += 64` (lines 321-323). The function's signature needs to change to take a chunk-index resolver instead of cursors. Caller (`set_voxel`) cascades the change. |
| `BlockHashingHandler` | `crates/bevy_naadf/src/aadf/block_hash.rs:67-354` | `add_block(hash, voxel_pairs, voxels_cpu) -> (voxel_pointer, is_new)` allocates from `free_voxel_slots` queue or extends `voxels_cpu.len() as u32`. Under R26 streaming the dedup is structurally misaligned (spatial addresses are deterministic per-chunk). **The architect decides** between (a) drop dedup on streaming, (b) keep dedup as refcount-only and compute canonical pointer spatially. The audit borderline-call section leans toward (a). |
| Edit-gate scaffolding template | `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs` (full file) | apply_*_defaults overlay + Update-schedule pin + before/after capture + assertion. New gate mirrors the structure but uses the streaming preset, content-decode metric, and `pin_streaming_window_camera` (NOT birdseye — birdseye Y conflicts with the residency window per `oasis_edit_visual.rs:326-340`). |
| Streaming-preset layered defaults | `crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:116-124` (`apply_streaming_aadf_parity_defaults`) | The template for "layer onto `apply_streaming_window_defaults` then add gate-specific mode flag". |
| GPU readback for content-decode | `crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:155-279` (`render_world_chunks_readback`); plus `WorldGpu::chunks_buffer`, `construction_gpu.window_indirection_buffer`, and the buffers under `crates/bevy_naadf/src/render/prepare.rs` | Extend: add `BLOCKS_SNAPSHOT` + `VOXELS_SNAPSHOT` latches; extend `render_world_chunks_readback` (or sibling system) to also dump `WorldGpu::blocks` + `WorldGpu::voxels`. |
| `Gate` enum + `apply_gate_defaults` dispatcher | `crates/bevy_naadf/src/cli.rs:397-499, 278-369, 505-537`; driver in `crates/bevy_naadf/src/bin/e2e_render.rs:68-103, 126-189` | One enum variant per gate + one match arm in `apply_gate_defaults` + one match arm in `as_kebab_str` + one post-App match arm in `e2e_render.rs`. Extend by one row each. |
| CPU edit oracles | `crates/bevy_naadf/src/aadf/edit.rs:91-177` (`apply_block_edit_cpu`, `apply_voxel_edit_cpu`) | CPU mirror of the GPU writes. Agnostic to the address scheme — they write at whatever pointer the caller supplies. **Reuse unchanged**, but their callers (now passing spatial pointers) determine where the CPU mirror is written. |
| `cpu_and_wgsl_chunk_index_agree` unit test — MISSING | n/a (gap — WGSL comments reference one at `lib.rs:276` and `chunk_calc.wgsl:284` but the test doesn't exist) | The audit recommends adding this as part of the W2 fix to pin the CPU↔WGSL spatial-address contract and catch future drift. Cheap; high-leverage. |

**Borderline calls** (full text in `00-reuse-audit.md` § 5): `BlockHashingHandler` may need to be partially or fully dropped on streaming. `process_edit_batch` likely needs replacement (incompatible signature change) rather than extension. `set_chunks_uniform_batch` at `data.rs:1099-…` was not in the brief but has the same bug class (CPU `chunk_idx` for the inside-chunk fast path is cursor-derived). The `small_edit_visual` / `small_edit_repro` gates exist but boot non-streaming presets and would not catch the streaming-specific regression.

---

## 4. Required reading (in order, before any action)

### A. Orchestration trace from prior session

These give context for **why** the W2 path is now broken and **what** the
post-R26 invariants are. Read in this order; skim where the file is long
and the section heading isn't load-bearing for W2.

1. `docs/orchestrate/streaming-edit-w2/00-reuse-audit.md` — full audit
   above. Always read first.
2. `docs/orchestrate/farlands-precision/27-impl-pagetable.md`, focus on:
   - § "Files modified" — the R26 touch list.
   - § "Side notes" items #1, #5, #6, #7, #9 — items #5 and #6 are the
     W2 flag; #1 is the writer/reader symmetry constraint; #7 is the
     dead hash_map binding (relevant if the architect chooses to drop
     `BlockHashingHandler`); #9 is the Q8 GPU-write-site audit table
     (confirms `world_change.wgsl` is R26-clean).
3. `docs/orchestrate/farlands-precision/26-architecture-pagetable.md`,
   focus on:
   - Q5 (lines around 952-960 — the SSoT-consts publication).
   - Q6 (the block-position-indexed addressing decision; note the
     architect's wobble between options A/B/C/D/E flagged in
     `27-impl-pagetable.md` side-note #3).
   - Q8 (the GPU write-site audit that R26 ran post-impl).

### B. Code on the renderer side (post-R26 truth)

These define what addresses the renderer reads — the spec the W2 CPU
edit path must mirror. Read **end-to-end**, not just the snippets cited:

4. `crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl` lines 307-365
   — page-table lookup + block/voxel address derivation. The verbatim
   address formulas at lines 346, 358-363.
5. `crates/bevy_naadf/src/assets/shaders/world_change.wgsl`:
   - lines 143-169 (`streaming_chunk_index_wc`).
   - lines 489-510 (`apply_chunk_change`).
   - lines 523-562 (`apply_block_change`).
   - lines 575-627 (`apply_voxel_change`).
6. `crates/bevy_naadf/src/lib.rs:276-316` — the R26 SSoT consts.
7. `crates/bevy_naadf/src/assets/shaders/common.wgsl:32-34` —
   `flatten_index` helper (the Rust mirror needs to be added).

### C. Code on the CPU edit-path side (the broken half)

8. `crates/bevy_naadf/src/world/data.rs`:
   - lines 235-398 (`set_voxel`, the single-voxel diagnostic path).
   - lines 721-1080 (`set_voxels_batch`, the production hot path).
   - lines 1099-… (`set_chunks_uniform_batch`, inside-chunk fast path —
     audit's borderline call; verify whether its CPU `chunk_idx`
     derivation also has the bug).
   - line 429 (`ray_traversal`, the CPU reader used by editor mouse-pick;
     the consumer of the CPU mirror layout).
   - the declarations of `voxels_cpu` and `blocks_cpu` (search for them
     in the file — they're load-bearing for the CPU mirror layout question).
9. `crates/bevy_naadf/src/aadf/edit.rs`:
   - lines 91-177 (`apply_block_edit_cpu`, `apply_voxel_edit_cpu`).
   - lines 250-338 (`process_edit_batch` — the cursor mirror; NB:
     side-note cites 237-258, real body is 250-338; cursor mutations at
     300-301 and 322-323).
   - lines 373-446 (`build_chunk_edit_window_from_world`,
     `set_voxel_in_window`).
10. `crates/bevy_naadf/src/aadf/block_hash.rs`:
    - lines 67-354 (`BlockHashingHandler`, especially `add_block` at 154
      and `alloc_voxel_slot` at 341-354).
11. `crates/bevy_naadf/src/render/construction/mod.rs`:
    - lines 815-953 (`extract_world_changes`).
    - lines 997-… (`populate_cpu_mirror_from_gpu_producer` — per-frame
      GPU→CPU mirror dump; on the path under the deeper scope).
12. `crates/bevy_naadf/src/render/prepare.rs:382-396` — confirms the GPU
    buffers are now sized `chunk_count * 64` per R26.

### D. Existing edit-path call entry points

13. `crates/bevy_naadf/src/editor/tools.rs` lines 160, 222, 285 (`sphere_brush`,
    `cube_brush`) — the brush call sites used by both production and the new
    edit-gate.
14. `crates/bevy_naadf/src/editor/mod.rs:135` (`apply_edit_tool`) — the
    dispatcher.

### E. Streaming primitives

15. `crates/bevy_naadf/src/streaming/windowed_slot_map.rs:144-211, 456-471`
    — `lookup_slot`, `local_of`, `is_in_window`, `pack`,
    `indirection_buffer`.
16. `crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:155-279` (readback
    pattern) and `:321-338` (`chunk_idx_via_indirection` CPU decoder).

### F. E2E gate scaffolding to mirror

17. `crates/bevy_naadf/src/e2e/farlands_walkback.rs:1147-1262` — SSIM
    pipeline (NOT used by the new gate's assertion, but the cold-start
    drain + capture cadence is reused).
18. `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs` — apply_*_defaults
    overlay + Update-schedule pin + before/after capture + brush call
    pattern. The architectural template. **Note the camera-pose gotcha
    at lines 326-340: birdseye Y conflicts with streaming residency window.**
19. `crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:116-124`
    (`apply_streaming_aadf_parity_defaults`) — the layered-defaults
    template ("layer `apply_streaming_window_defaults` then add own mode flag").
20. `crates/bevy_naadf/src/e2e/streaming_window.rs` — `apply_streaming_window_defaults`,
    `pin_streaming_window_camera`, walk-tick counters.
21. `crates/bevy_naadf/src/e2e/framebuffer.rs:1-498` — `Framebuffer`,
    `Rect`, `mean_pixel_delta`, `region_mean`, `save_png` (utility, not
    the assertion).
22. `crates/bevy_naadf/src/e2e/readback.rs:1-38` — `shoot_primary_window`,
    `E2eScreenshot` (diagnostic captures).
23. `crates/bevy_naadf/src/cli.rs:397-499, 278-369, 505-537` — `Gate`
    enum + `apply_gate_defaults` + `as_kebab_str`. New gate adds one
    row to each.
24. `crates/bevy_naadf/src/bin/e2e_render.rs:68-103, 126-189` — driver
    wiring (mode-flag short-circuit + post-App assertion match).
25. `crates/bevy_naadf/src/e2e/mod.rs:494` (`add_e2e_systems`) — where
    per-gate Update systems get wired conditionally on `args.<gate>_mode`.

---

## 5. Forbidden moves (binding; per handoff + project CLAUDE.md)

1. **NO `cargo run --bin bevy-naadf` as a verification step.** Per
   `/mnt/archive4/DEV/bevy-naadf/CLAUDE.md`. The user does the live
   visual check on the binary. Verification surface is `cargo build
   --workspace`, `cargo test --workspace --lib`, and the named
   `e2e_render` gates (`--gate farlands-walkback`, the new streaming-edit
   gate, etc.).
2. **NO regression of R3.** `cargo run --release --bin e2e_render --
   --gate farlands-walkback` must continue to produce 7/7 hard-required
   SSIM PASS across three consecutive runs after the W2 fix. Wrap each
   gate invocation with `timeout 900s`. **Three consecutive runs** —
   indeterminism is real on streaming and a single PASS is a fluke per
   `21-brute-force-summary.md`. If the W2 fix regresses this, the fix is
   not yet complete.
3. **NO touching** the precision Shape A-lite fix, the v1 generation tag,
   the v2 admissions queue, the palette voxel coloring, the 50k pre-warm,
   the SSIM gate machinery, the slot pool, the `WindowedSlotMap` slot-
   allocation logic, or any GPU-side allocation primitive. R26 explicitly
   eliminated GPU-side allocators (no atomic cursors, no
   `block_voxel_count`, no per-slot cursors). Any new code in the edit
   path must respect that constraint. (Reading these for context is OK;
   editing them is not, unless the architect explicitly designs in a
   touch and the user approves at a gate.)
4. **NO commits without explicit user instruction.** Per global
   `/home/midori/.claude/CLAUDE.md`. Delegate the checkpoint commits to
   the orchestrator's commit sub-agent.
5. **NO speculative second fix attempts.** Per `/delegate` diagnose-first
   protocol: if the first fix doesn't move the symptom (where the
   "symptom" here means "new edit-gate fails to PASS, OR `farlands-walkback`
   regresses"), the NEXT dispatch is a read-only diagnostic, not another
   fix attempt. The orchestrator decides; sub-agents do not propose
   speculative iterations.
6. **NO assuming the side-note is correct without verifying.** It's an
   unverified flag. The first substantive dispatch's first job is to
   reproduce empirically.
7. **NO inventing line numbers or file paths.** Every file:line ref in
   your deliverable must be verified with Read or Grep against the
   worktree at `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`.
8. **NO Bevy-only microoptimizations** beyond what's needed to satisfy
   the spatial address contract — per `bevy-naadf-faithful-port-rule` in
   global memory. Default = match the post-R26 spec; any divergence
   needs explicit user approval.
9. **Anti-pattern from prior sessions: do NOT widen the fix scope
   beyond what the user approved.** The user approved the deeper-scope
   fix (change-pointer math + CPU mirror layout). Do not also drag in
   collapsing the four WGSL `streaming_chunk_index_*` copies, adding
   the `cpu_and_wgsl_chunk_index_agree` unit test as a separate dispatch
   pass, fixing `set_chunks_uniform_batch`'s `chunk_idx` (audit
   borderline call), or other audit observations, **unless the architect's
   design explicitly includes them and you (the next agent) flag the
   widening upfront in your group-file side-notes section.**
10. **Methodology constraint — e2e-gate authoring discipline (binding).**
    Per `/home/midori/.claude/skills/delegate/SKILL.md` § "E2e gate
    authoring discipline": the new edit-gate is authored and run pre-fix
    in `impl-gate` phase. **The fix is NOT applied in the same dispatch.**
    The pre-fix gate run produces (a) a `FAIL` (or "decoded bytes ≠ brush
    intent" assertion failure) for the deeper-scope verification, and (b)
    captured PNG framebuffers as a side-effect for diagnostic purposes.
    The user verifies the gate's correctness (that it's measuring the
    right thing) BEFORE the fix dispatch. Then `impl-fix` applies the W2
    fix and re-runs the new gate (now PASSes) + `farlands-walkback` (3×
    7/7 PASS).
11. **No Bash command longer than `timeout 900s …` for any e2e_render
    invocation.** Per global memory `feedback-e2e-gates-must-fail-fast`.
    A hanging gate is worse than a failing one.
12. **For dispatched sub-agents: the implementation log
    (`04-impl-gate.md`, `05-impl-fix.md`) MUST include "verbatim full
    output" of the gate runs**, not summaries. Three consecutive runs of
    `farlands-walkback` post-fix means three copies of the SSIM check
    output. The orchestrator may not read them all but they need to be
    there for the user.

---

## 6. Worktree state

- **Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`
- **Branch:** `feat/streaming-world`
- **HEAD at start of this orchestration:** `9be5df3 — checkpoint: R26 CPU
  page-table impl + post-impl audit findings (pre-streaming-edit-w2
  investigation)`. The R26 impl and the `27-impl-pagetable.md` deliverable
  are committed at this checkpoint.
- **Prior session's full trace:** `docs/orchestrate/farlands-precision/`
  (00…27, README.md).
- **Bevy** 0.19, **WGPU** version per workspace `Cargo.toml`.
- **Streaming preset CLI:** `--grid-preset procedural-streaming`.
- **The probe-gate for R3 regression:** `timeout 900s cargo run --release
  --bin e2e_render -- --gate farlands-walkback`. PNGs land at
  `target/e2e-screenshots/farlands-walkback/dist-*/`. The SSIM threshold
  is `0.9`. The gate is in `crates/bevy_naadf/src/e2e/farlands_walkback.rs`.

---

## 7. Predict-the-outcome line (orchestrator-recorded, pre-impl)

Per `/delegate` skill's "predict-the-outcome rule" (sanity check before
post-fix dispatch): **if the W2 fix is correct, the new edit-gate's
content-decode assertion will PASS (the decoded GPU bytes at the spatial
address will match the brush's intent), AND `farlands-walkback` will
continue to produce 7/7 hard-required SSIM PASS across three consecutive
runs.** If the new gate continues to FAIL post-fix, the fix is wrong (not
"needs more tuning") and diagnose-first fires. If `farlands-walkback`
regresses post-fix from 7/7 to anything else, the fix is wrong and
diagnose-first fires. **No speculative iteration on the same hypothesis
class.**

The orchestrator records this here so the post-fix comparison is honest.
