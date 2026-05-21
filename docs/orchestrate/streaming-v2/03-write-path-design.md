# 03 — streaming-v2 WRITE-path design (Phase 2 architect)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Author:** Phase 2 WRITE-path architect (delegate-architect dispatch)
**Required reading completed:** `01-context.md`, `00-reuse-audit.md`, `02-port-surface.md`,
old-worktree `streaming-edit-mousepaint/03-gate-hardening.md` + `00-reuse-audit.md`,
`streaming-edit-w2/03-design.md` § 0 + § 1 + § 2, `streaming-edit-w2/05-impl-fix.md` § 8,
plus verified code reads on the streaming-v2 worktree at HEAD `f10798c+0` (clean).

---

## 1. TL;DR

**Recommendation: Option B — snapshot resource (slot-major streaming
shadow of `chunks_cpu`/`blocks_cpu`/`voxels_cpu`), populated on
streaming-segment admission, read by `build_chunk_edit_window_from_world`
under streaming.**

**Single most load-bearing reason:** Option B preserves the
"CPU mirror stays empty under streaming" W2 invariant verbatim while
fixing the bug at exactly the layer where it occurs. The flat
`chunks_cpu` / `blocks_cpu` / `voxels_cpu` arrays — already shaped for
the dense, world-extent C# port — stay empty under streaming (no
typestate violation: their addressing scheme stays "flat world
chunk-pos" only). The streaming-shadow snapshot — a sibling resource
addressed by R26 spatial chunk-idx — is the streaming-only addressing
scheme made explicit, with a single owner (the streaming admission
path) and a single consumer (`build_chunk_edit_window_from_world`
under streaming). The two addressing schemes the old branch silently
co-mingled inside `WorldData` (audit § B "two addressing schemes
coexisting in the same module") become two named, owner-distinct
resources. Option A keeps them co-mingled; Option C requires writing
a brand-new WGSL entry point plus a new readback path on the WRITE
side that doesn't exist on main, and pushes structural debt elsewhere.

Sized for the residency window only (16×2×16 segments × 4096 chunks
per slot = `~52 MB chunks_shadow + ~520 MB voxels_shadow + ~520 MB
blocks_shadow` at full residency; same memory footprint as Option A
because the budget is set by the WGSL buffers' size, not by the
chosen Rust shape).

The chosen recommendation is **subject to the user's hard gate** —
the gate ahead picks between A/B/C, and § 9 lays out the case from
both sides.

---

## 2. Background: the bug

### 2.1 Restated

Under the streaming preset, `WorldData::chunks_cpu` / `blocks_cpu` /
`voxels_cpu` are kept empty by intent (the W2 invariant — see
`streaming-edit-w2/03-design.md` § 0 plus the old branch's docblock
the audit row 6 calls out for re-add at NEW
`render/construction/extract.rs:~80-90`). The brush's mixed-chunk
write path rebuilds each touched chunk's PRE-EDIT 2048-u32 voxel
window from these CPU buffers, overlays the brushed voxels, then
sends the result to the GPU via `apply_chunk_change` /
`apply_block_change` / `apply_voxel_change`. Under streaming the
rebuild reads from empty buffers, gets an all-zero window, and the
GPU dispatch writes ZERO for every non-brushed voxel in the chunk —
wiping the noise-generated terrain in mixed chunks while the brushed
voxels themselves land.

User QA verbatim (`01-context.md` § 4, 2026-05-20):
> "edits with mouse cursor malform chunks around them, while leaving
> approximately half of the correct imprint"

### 2.2 Verified file:line refs on `feat/streaming-v2`

All verified with `Read` against the streaming-v2 worktree HEAD:

**The rebuild call sites — the WRITE-path bug.** Both branches of the
parallel/serial split, both calling the same helper with the same
empty CPU slices:

- `crates/bevy_naadf/src/world/data.rs:712-718` (the
  `bevy_tasks::ComputeTaskPool` parallel branch's
  `s.spawn(async move { … build_chunk_edit_window_from_world(
  chunks_cpu_ro, blocks_cpu_ro, voxels_cpu_ro, t.chunk_idx) … })`
  block).
- `crates/bevy_naadf/src/world/data.rs:735-740` (the serial fallback
  branch — same call signature, same empty slices).
- `chunks_cpu_ro` / `blocks_cpu_ro` / `voxels_cpu_ro` declared at
  `world/data.rs:702-704` as `&[u32]` borrows of `self.chunks_cpu` /
  `blocks_cpu` / `voxels_cpu`.

**The rebuild helper itself** — byte-identical to the old branch's
version per audit § CC-3:

- `crates/bevy_naadf/src/aadf/edit.rs:389-442` —
  `build_chunk_edit_window_from_world(chunks_cpu, blocks_cpu,
  voxels_cpu, chunk_idx) -> Vec<u32>`. Line 396 reads
  `chunks_cpu[chunk_idx]` directly (panicking on empty slice unless
  changed to `.get(…).unwrap_or(…)` — the old branch added the
  `unwrap_or` defense per `streaming-edit-w2/05-impl-fix.md` § 8.6).

**The "chunk_idx = flat" derivation** for the parallel/serial task
input (note: on `feat/streaming-v2` the streaming branch DOES NOT
yet exist — the `chunk_idx_flat = if is_streaming { 0usize } …`
guard at OLD `world/data.rs:857-864` is **not yet on main**; the
NEW branch at `:677-685` always computes flat):

- `crates/bevy_naadf/src/world/data.rs:677-684` — the
  `chunk_idx = flat`-pos computation + the
  `if chunk_idx >= self.chunks_cpu.len() { continue; }` gate that
  early-returns under streaming (mirror is empty → `chunks_cpu.len()
  = 0` → every chunk_idx fails the bound → every edit dropped).
  This is the **non-streaming**-only protection that needs the §
  8.1-equivalent widening.

**The READ-side symmetric rot** (audit row 8 — same root cause per
audit § S7):

- `crates/bevy_naadf/src/world/data.rs:393-399` —
  `ray_traversal`'s 4th touchpoint (`chunk_idx >= self.chunks_cpu.len()`
  → return None).
- `crates/bevy_naadf/src/world/data.rs:524-528` —
  `get_voxel_type`'s `chunk_idx >= chunks_cpu.len()` guard.
- `crates/bevy_naadf/src/world/data.rs:326, :331-332, :337-341,
  :374-384` — the other three streaming-incompatible touch points
  in `ray_traversal` (verified by Read).

**The CPU-mirror-empty design intent** (the W2 invariant) lives in
the old branch's `render/construction/mod.rs:1017-1036` and is NOT
on main (audit row 6) — re-adding the docblock at
`crates/bevy_naadf/src/render/construction/extract.rs:~80-90`
(approved divergence § 6.5) MUST come bundled with the WRITE-path
fix, otherwise a future agent re-derives the bug.

**Pre-existing GPU→CPU readback infrastructure on main** — already
landed by the vox-gpu-rewrite W5.3-fix orchestration (D1 fix):

- `crates/bevy_naadf/src/render/construction/readback.rs:136`
  (`populate_cpu_mirror_from_gpu_producer`) — ONE-SHOT
  `copy_buffer_to_buffer + map_async + Device::poll(Poll)` state
  machine that drains `WorldGpu::{chunks, blocks, voxels}` back into
  `WorldData::{chunks_cpu, blocks_cpu, voxels_cpu}` at startup on
  the W5 install path (`model_data.is_some()`). Stages
  `NotStarted → CursorPending → ChunksPending → BlocksPending →
  VoxelsPending → Done`. Per the docblock at `:120-125`:
  "~16 MiB chunks + N MiB blocks + M MiB voxels — N+M+~32 MiB total
  — ~10-20 ms one-shot at startup."
- `crates/bevy_naadf/src/render/construction/mod.rs:227-243` — the
  `cpu_mirror_populated: bool` one-shot latch.
- This infrastructure is the load-bearing reusable surface for
  Option A and Option B; the bullet "this is shaped for the W5
  install path only" is documented at `readback.rs:120-145` and the
  legacy short-circuit at `:158-166`.

---

## 3. Option A — lazy-populate CPU mirror on GPU-side admission

### 3.1 Approach

Every time a segment is admitted into the streaming residency window
(see `streaming/residency.rs::Residency::admissions_this_frame` on
the old branch), the GPU producer runs
`naadf_gpu_producer_node` against the slot's chunk_calc + bounds_init
pipelines. After producer dispatch, the GPU's `chunks` / `blocks` /
`voxels` buffers carry the slot's content at spatial addresses
`slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`. Option A adds a
streaming variant of `populate_cpu_mirror_from_gpu_producer`
(`readback.rs:136`) that runs on a per-admission basis (not just
one-shot at startup):

1. **Trigger.** A new render-extract system observes admissions from
   `Residency::admissions_this_frame()` and per-admission issues
   `copy_buffer_to_buffer + map_async` to copy only the admitted
   slot's chunks/blocks/voxels back to staging. Sizing: per admission
   `4096 chunks × 8 B = 32 KiB chunks_pair_staging` + `262 144 u32 ×
   4 B = 1 MiB blocks_staging` + `262 144 u32 × 4 B = 1 MiB
   voxels_staging` (using R26 constants `CHUNKS_PER_SLOT = 4096` +
   `VOXEL_U32S_PER_CHUNK_BUDGETED = 64` + `BLOCKS_PER_CHUNK = 64` —
   added in this orchestration via `lib.rs:~286-316`).
2. **Densify.** When the map_async fires, copy the slot's staging
   data into `WorldData::{chunks_cpu, blocks_cpu, voxels_cpu}` at
   spatial offsets `slot * CHUNKS_PER_SLOT` /
   `slot * CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK` /
   `slot * CHUNKS_PER_SLOT * VOXEL_U32S_PER_CHUNK_BUDGETED`. The
   Vecs **lazy-extend** to `slot_count * CHUNKS_PER_SLOT` etc. (or
   pre-allocate to full window capacity at residency install).
3. **Eviction.** On segment eviction, the slot's data stays in the
   Vec (it's now stale — the slot is now bound to a different world
   segment) UNTIL the new admission overwrites it. No active free.

The CPU mirror is now "lazy-densified for the residency window."
`build_chunk_edit_window_from_world` reads at spatial index `slot *
CHUNKS_PER_SLOT + chunk_in_seg_idx` and gets the live content (the
GPU's noise-generated terrain for unedited chunks, the brush's
prior edit content for edited chunks). The bug disappears — the
rebuild reads what the GPU has.

### 3.2 Where in the Bevy schedule

The readback is naturally an `ExtractSchedule` system that runs
**after** `naadf_gpu_producer_node` (which lives in the render
graph). The existing `populate_cpu_mirror_from_gpu_producer` at
`readback.rs:136` already runs in `ExtractSchedule` and stitches a
cross-frame state machine across the `map_async` callback. The
streaming variant extends this state machine (or runs a parallel
copy) to handle N pending admissions per frame.

Critical ordering: the readback must complete BEFORE
`extract_world_changes` drains `pending_edits.batches` to the render
world — otherwise an edit on the freshly-admitted slot could see a
half-populated mirror. Practically this means the brush's first
edit on a freshly-admitted segment has to wait ≥1 frame (the
admission frame N's producer dispatch + frame N+1's
copy_buffer_to_buffer + frame N+2's map_async callback resolve).
Three-frame admission-to-edit latency is the price.

### 3.3 Growth pattern

Two sub-choices for how the CPU Vecs grow:

**A.1 — Lazy-extend `Vec<u32>` at spatial offset.** What the OLD
branch did per `streaming-edit-w2/05-impl-fix.md` items 6+11. On
first slot's data lands at slot 0 = offset 0; later slots at offset
`slot * BLOCKS_PER_CHUNK * CHUNKS_PER_SLOT` etc. Spatial offset for
slot index 26 644 (the "first mixed-chunk edit at offset ~109M" the
audit § S5 names) = ~109 million u32s = ~437 MB just for voxels_cpu.
**S5 memory time-bomb.**

**A.2 — Pre-allocate to full residency-window capacity.** At
`Residency` install (`install_procedural_streaming_world`), size
the three Vecs to `max_segments_in_window * SEGMENT_CHUNKS *
CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK` (etc.) up front. Memory: at the
default residency `Residency::empty(args.max_segments_per_frame)` =
unbounded window-capacity (= 16×2×16 segments = 512 slots), the
voxels_cpu Vec sizes to `512 * 4096 * 64 = 134_217_728 u32 = ~512 MB`
just for voxels_cpu, plus `512 * 4096 * 64 = ~512 MB` for blocks_cpu,
plus `512 * 4096 = 2_097_152 chunks * 4 B = ~8 MB` for chunks_cpu
(if storing only the `.x` half, ~16 MB for the pair). Total CPU
mirror: ~1 GB.

**A.3 — HashMap or R26 page-table.** Per audit row 22 (BORDERLINE):
swap the dense `Vec<u32>` for a `HashMap<u32, ChunkContent>` (or a
fixed-budget paged structure). The R26 page-table design (mentioned
in old `docs/orchestrate/farlands-precision/{26,27}-*-pagetable`) is
the canonical sparse-pointer data structure. Memory: proportional to
the working set of edited slots × (slot content size). For 100
edits across distinct slots, ~100 × 1 MiB = ~100 MiB.

### 3.4 Symmetric READ-path fix

Option A automatically fixes the READ-path too: `ray_traversal`'s
`chunk_idx >= self.chunks_cpu.len()` guard at `world/data.rs:397-399`
still fires for unresident chunks (CPU mirror only has resident
slots), but resident chunks now have content. `get_voxel_type`'s
guard at `:528` behaves the same. **Plus** the spatial-address
math for read-path indexing has to be added (today the bare
`chunk_idx = chunk_pos.x + … * size_in_chunks.x * …` flat index at
`:393-396` doesn't match A's slot-major layout) — so under Option A
the audit row 8 widening becomes
"replace the 4 ray_traversal touchpoints with `streaming_chunk_index`
SSoT resolutions AND widen the bounds checks" (same shape the old
branch attempted; old branch never tested the read path against a
densified mirror because they never densified it).

The combination is symmetric: WRITE reads from the same densified
mirror at the same spatial address READ does.

### 3.5 R26 page-table interaction

Per Step 4 Q&A 2026-05-21: **"if A wins (lazy-densify CPU mirror),
fold R26 design into Phase 2"**. The R26 page-table as an explicit
data structure is the right shape for A.3 above (HashMap/page-table).
But the OLD branch shipped A.1 (lazy-extend `Vec<u32>`) and it
worked behaviourally — the S5 memory time-bomb fired but didn't
block functionality. Three viable sub-paths for the R26 question
under Option A:

- **A.1 (lazy-extend Vec) — defer R26 to follow-up.** Match the old
  branch verbatim. Document the S5 memory cost in the design.
  Smallest blast radius; technical debt explicit.
- **A.2 (pre-alloc to full window) — defer R26.** Fixed worst-case
  memory cost, predictable; ~1 GB at the default window size. May
  exceed the user's machine's RAM budget for testing.
- **A.3 (HashMap / R26 page-table) — fold R26 into Phase 3a or 3b.**
  Adds ~600-1200 LOC to Phase 3 scope (per old farlands-precision/27
  estimates). Cleanest long-term; biggest near-term scope expansion.

If A wins, my recommended sub-path is **A.3 with R26 page-table as a
Phase 3b deliverable** (not a Phase 2 design item) — the page-table
data structure design IS already in the old `docs/orchestrate/farlands-
precision/{26,27}-*-pagetable.md` set and can be reapplied verbatim;
the Phase 3 dispatch is mechanical.

### 3.6 W2 invariant

**Explicitly broken.** The old invariant "CPU mirror stays empty
under streaming" is gone. New invariant: "CPU mirror is densely
populated for the residency window under streaming, sparse outside
it." Document the new invariant in `render/construction/extract.rs:
~80-90` (replacing approved divergence § 6.5's verbatim re-add with
the new statement).

### 3.7 Per-file impact list (Option A)

- `crates/bevy_naadf/src/render/construction/readback.rs` — extend
  with streaming-admission readback path (~+200 LOC). Add
  per-admission state machine that runs as long as
  `Residency::admissions_this_frame()` is non-empty. Coordinate
  with the existing one-shot W5 readback (which is still needed for
  the `Vox` install path).
- `crates/bevy_naadf/src/render/construction/mod.rs:227-243` —
  extend `cpu_mirror_populated` semantics from one-shot to
  per-slot-bitset (`pub slot_mirror_populated: BitSet<usize>` or
  equivalent).
- `crates/bevy_naadf/src/world/data.rs:677-684` — add `streaming`
  branch to the chunk_idx computation, mirroring old branch's
  `:835-870` (the `if is_streaming { chunk_idx = streaming_chunk_index(…)
  } else { flat }`). Skip the `chunk_idx >= chunks_cpu.len()` guard
  on streaming (the spatial chunk_idx is into a densified region
  now).
- `crates/bevy_naadf/src/world/data.rs:712-718` + `:735-740` — the
  call sites get the spatial chunk_idx. `build_chunk_edit_window_from_world`
  signature unchanged.
- `crates/bevy_naadf/src/aadf/edit.rs:389-442` — defensive
  `.get(…).unwrap_or(…)` per `streaming-edit-w2/05-impl-fix.md`
  § 8.6 to handle unresident chunk reads gracefully (= return empty
  window, which IS the correct result for an unresident chunk).
- `crates/bevy_naadf/src/streaming/residency.rs` — add
  `is_streaming(&self) -> bool` method (approved divergence § 6.2).
- `crates/bevy_naadf/src/streaming/mod.rs` — free fn `is_streaming(
  opt: Option<&Residency>) -> bool` (approved divergence § 6.2).
- `crates/bevy_naadf/src/lib.rs` — re-add R26 constants
  (`CHUNKS_PER_SLOT`, `BLOCKS_PER_CHUNK`,
  `VOXEL_U32S_PER_CHUNK_BUDGETED`, `VOXEL_U32S_PER_BLOCK`) at
  `:~286-316` (the location the OLD branch used; on streaming-v2
  these were deleted by D-refactor / never landed — verified by
  grep returning no matches).
- `crates/bevy_naadf/src/render/construction/extract.rs:~80-90` —
  new docblock for the densified-mirror invariant (the **revised**
  W2 invariant statement).
- **PLUS** the four-touchpoint READ-path widening of
  `ray_traversal` per audit row 8.

**LOC estimate:** ~+800-1200 LOC for A.1 / A.2 (without R26
page-table); ~+1800-2400 LOC for A.3 (with R26 page-table).

### 3.8 Performance characteristics (Option A)

- **GPU→CPU readback cost per admission.** ~1-2 MiB per slot (chunks
  pair + blocks + voxels), plus the `map_async + Device::poll(Poll)`
  cross-frame latency (~3 frames on native; potentially more on
  WebGPU per the docblock at `readback.rs:120-125`).
- **Edit batch path cost.** Same as non-streaming path — the rebuild
  reads from a populated Vec at the spatial address; no extra
  branching.
- **CPU mirror size growth.** A.1: ~437 MB-1 GB on first edit at
  high spatial offset. A.2: ~1 GB pre-allocated. A.3: working-set
  bounded ~100-500 MB.

### 3.9 Failure modes (Option A)

1. **First-edit-on-freshly-admitted-slot race.** The admission triggers
   the readback; the user clicks before the readback resolves; the
   brush reads from an unpopulated slot → bug recurs but smaller-scope
   (first edit on first-admitted slot only). Mitigation:
   `pending_edits` are buffered; brushes that arrive before readback
   resolves get queued one frame.
2. **Slot evicted-then-readmitted.** Slot N is admitted with world
   segment A; A's data lives in slot N's CPU mirror region. The
   window shifts, slot N gets bound to segment B; the slot's CPU
   mirror region still has A's stale data. **Mitigation:** the
   eviction system must zero or invalidate the slot's CPU mirror
   region (or trigger a fresh readback). One-line addition to the
   admission/eviction loop.
3. **Memory pressure on small machines.** A.2's ~1 GB allocation may
   exceed the user's RAM at residency install. Mitigation: A.3
   (page-table) or A.1 (lazy-extend with documented S5 cost).
4. **Cross-platform readback latency on WebGPU.** The docblock at
   `readback.rs:120-125` notes the cross-frame state machine works
   on web, but admission frequency is bounded by the
   `Device::poll(Poll)` no-op + JS event loop on web. Edit latency
   may grow to 5-10 frames on web.

---

## 4. Option B — snapshot resource

### 4.1 Approach

A new main-world resource `WorldDataSnapshot` lives sibling to
`WorldData`, owning slot-major shadow buffers that mirror the GPU's
`chunks` / `blocks` / `voxels` at R26 spatial addresses. The
`chunks_cpu` / `blocks_cpu` / `voxels_cpu` arrays inside `WorldData`
stay empty under streaming (W2 invariant preserved verbatim).

```rust
// crates/bevy_naadf/src/streaming/snapshot.rs — NEW FILE
//
// Slot-major shadow of WorldGpu::{chunks, blocks, voxels} for the
// streaming preset's CPU consumers (ray_traversal,
// build_chunk_edit_window_from_world, get_voxel_type).
//
// Populated on admission via the existing GPU→CPU readback state
// machine (extending readback.rs:136); evicted on segment eviction.
pub struct WorldDataSnapshot {
    /// Per-resident-slot chunks `.x` channel (state + AADF). Sized
    /// to `max_slot_count * CHUNKS_PER_SLOT = 512 * 4096 =
    /// 2_097_152 u32 = ~8 MB`. Indexed by spatial chunk_idx.
    /// Unresident slots = sentinel `0xFFFF_FFFF`.
    pub chunks_shadow: Vec<u32>,
    /// Per-resident-slot blocks. Sized to `max_slot_count *
    /// CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK = 512 * 4096 * 64 =
    /// 134_217_728 u32 = ~512 MB`. Indexed by `chunk_idx_spatial *
    /// BLOCKS_PER_CHUNK + block_pos_flat`.
    pub blocks_shadow: Vec<u32>,
    /// Per-resident-slot voxels. Sized to `max_slot_count *
    /// CHUNKS_PER_SLOT * VOXEL_U32S_PER_CHUNK_BUDGETED = 512 *
    /// 4096 * 64 = 134_217_728 u32 = ~512 MB`. Indexed by
    /// `chunk_idx_spatial * VOXEL_U32S_PER_CHUNK_BUDGETED +
    /// block_pos_flat * VOXEL_U32S_PER_BLOCK + voxel_pair`.
    pub voxels_shadow: Vec<u32>,
    /// Per-slot "populated" flag. Set on first admission readback;
    /// cleared on eviction. Read by ray_traversal /
    /// build_chunk_edit_window_from_world to detect unresident /
    /// in-flight slots.
    pub slot_populated: Vec<bool>,
}

impl WorldDataSnapshot {
    pub fn new(max_slot_count: usize) -> Self { … }

    /// Returns `Some(chunk_word)` if the slot is populated; `None`
    /// otherwise. Callers treat `None` as "unresident chunk" →
    /// treat as Empty / step past in ray_traversal.
    pub fn chunk_at_spatial(&self, spatial_idx: u32) -> Option<u32> { … }

    pub fn block_at_spatial(&self, spatial_idx: u32, block_in_chunk: u32) -> Option<u32> { … }

    pub fn voxel_pair_at_spatial(&self, spatial_idx: u32, voxel_pair_idx: u32) -> Option<u32> { … }
}
```

### 4.2 How streaming admission writes to it

The same GPU→CPU readback Option A uses. The functional difference
is **where the readback writes**:

- **Option A:** writes into `WorldData::{chunks_cpu, blocks_cpu,
  voxels_cpu}` at spatial offsets (= densifies the flat Vec at
  spatial addresses).
- **Option B:** writes into a *separate* `WorldDataSnapshot` resource's
  shadow Vecs at spatial offsets (= keeps `WorldData::*_cpu` empty,
  the shadow IS the streaming address space).

The readback pipeline (state machine in `readback.rs:136-`) is reused
verbatim for the streaming admission path — the only edit is the
write destination resolver: under streaming, write to
`WorldDataSnapshot::{chunks_shadow, blocks_shadow, voxels_shadow}`
via main-world resource access; under non-streaming, the existing
W5 path still writes to `WorldData::{chunks_cpu, blocks_cpu,
voxels_cpu}`.

The streaming readback runs **per-admission**, not one-shot —
extension of the state machine to handle N pending admissions per
frame.

### 4.3 How `build_chunk_edit_window_from_world` consumes it

New signature on `aadf/edit.rs:389-442`:

```rust
pub fn build_chunk_edit_window_from_world(
    chunks_cpu: &[u32],
    blocks_cpu: &[u32],
    voxels_cpu: &[u32],
    snapshot: Option<&WorldDataSnapshot>,    // NEW
    chunk_idx_flat: usize,                    // existing semantic — non-streaming
    chunk_idx_spatial: u32,                   // NEW — for streaming
) -> Vec<u32> {
    if let Some(snap) = snapshot {
        // Streaming branch — read from the shadow at spatial address.
        // If slot unpopulated, return all-zero window (= "treat as
        // empty terrain", correct semantic for unresident edits).
        let Some(chunk_raw) = snap.chunk_at_spatial(chunk_idx_spatial)
        else { return vec![0u32; 2048]; };
        // … decode chunk → blocks_shadow → voxels_shadow at spatial
        //   addresses (mirrors the existing dense decode at
        //   `:413-442`, but indexes the shadow buffers).
    } else {
        // Non-streaming branch — verbatim existing impl.
        … chunks_cpu[chunk_idx_flat] …
    }
}
```

The two branches share the decode logic via an inner helper
(`decode_chunk_window(chunk_raw, blocks_provider, voxels_provider)`)
that takes closures for the block/voxel reads. Roughly +50 LOC at
`aadf/edit.rs`.

### 4.4 Symmetric READ-path fix

`ray_traversal` + `get_voxel_type` + `build_chunk_edit_window_from_world`
all read through the same `Option<&WorldDataSnapshot>` parameter
under streaming. The 4-touchpoint `ray_traversal` widening (audit
row 8) lands as:

1. Touchpoint #1 (`size_v` bounds at `:326`) — read window extent
   from `Residency::window_size_voxels()` under streaming, else
   world extent.
2. Touchpoint #2 (`world_min/max` 0.1 inset at `:331-332`) — same
   conditional.
3. Touchpoint #3 (per-step bounds at `:374-384`) — same conditional;
   under streaming, exit returns SKY (no hit), not None.
4. Touchpoint #4 (`chunks_cpu.len()` guard at `:397-399`) — under
   streaming, read the chunk word via
   `snapshot.chunk_at_spatial(streaming_chunk_index(chunk_pos))`;
   `None` returns SKY (= treat as unresident → step past via DDA, or
   None per faithful-port discipline; design canon TBD by Phase 3
   impl).

`get_voxel_type` (`world/data.rs:515-582`) — same 3-layer descent
re-pointed through the snapshot's `chunk_at_spatial` /
`block_at_spatial` / `voxel_pair_at_spatial` under streaming.

Symmetric: WRITE and READ both consult the snapshot at the same
spatial address; the W2 invariant on the original CPU mirror stays
verbatim.

### 4.5 W2 invariant

**Preserved.** `WorldData::{chunks_cpu, blocks_cpu, voxels_cpu}`
stay empty under streaming. The new `WorldDataSnapshot` resource
makes the streaming address space EXPLICIT and named — the audit's
§ B "two addressing schemes coexisting in the same module" smell is
fixed by giving each addressing scheme its own owner type.

### 4.6 Per-file impact list (Option B)

- `crates/bevy_naadf/src/streaming/snapshot.rs` — NEW FILE,
  ~+200-400 LOC. The `WorldDataSnapshot` resource + lookup methods +
  population/eviction primitives.
- `crates/bevy_naadf/src/render/construction/readback.rs` — extend
  with streaming-admission readback path (~+250-300 LOC). Writes to
  `WorldDataSnapshot` instead of `WorldData::*_cpu` under streaming.
- `crates/bevy_naadf/src/render/construction/mod.rs:227-243` —
  extend `cpu_mirror_populated` semantics (same as Option A).
- `crates/bevy_naadf/src/aadf/edit.rs:389-442` — new
  `Option<&WorldDataSnapshot>` parameter + `chunk_idx_spatial`
  parameter to `build_chunk_edit_window_from_world`. Inner branch
  decodes from shadow under streaming. ~+50-100 LOC.
- `crates/bevy_naadf/src/world/data.rs:712-718` + `:735-740` — pass
  the snapshot + spatial chunk_idx to the rebuild call. Need
  Bevy-side access to the snapshot resource: `set_voxels_batch`
  takes `Option<&WorldDataSnapshot>` parameter (added to the
  signature; threads through 5 callers per audit row 9 — same shape
  as `Option<&Residency>` thread-through).
- `crates/bevy_naadf/src/world/data.rs:324-508` — `ray_traversal`
  gets `Option<&WorldDataSnapshot>` parameter; 4 touchpoint widening
  consults the snapshot.
- `crates/bevy_naadf/src/world/data.rs:515-582` — `get_voxel_type`
  same.
- `crates/bevy_naadf/src/editor/mod.rs:106-217` — `apply_edit_tool`
  takes `Option<Res<WorldDataSnapshot>>` resource access, threads
  through to `ray_traversal` + brush dispatchers.
- `crates/bevy_naadf/src/editor/tools.rs:226-285` — three brush
  helpers + `apply_solid_brush` thread the snapshot to
  `set_voxels_batch`.
- `crates/bevy_naadf/src/streaming/residency.rs` — `is_streaming`
  method per approved divergence § 6.2.
- `crates/bevy_naadf/src/streaming/mod.rs` — free fn `is_streaming(
  opt: Option<&Residency>)` per § 6.2.
- `crates/bevy_naadf/src/lib.rs` — re-add R26 constants (same as
  Option A's `:~286-316` location).
- `crates/bevy_naadf/src/render/construction/extract.rs:~80-90` —
  W2 invariant docblock per approved divergence § 6.5 **stays
  verbatim** (the invariant is preserved).

**LOC estimate:** ~+800-1200 LOC. Slightly larger than A's mid case
because of the extra resource type + thread-through; comparable to
A.3 (HashMap variant).

### 4.7 Performance characteristics (Option B)

- **GPU→CPU readback cost per admission.** Identical to Option A.
  Same `map_async + Device::poll` pattern; same ~1-2 MiB per slot;
  same cross-frame state machine; same 3-frame latency.
- **Edit batch path cost.** ~Same as Option A. One extra resource
  lookup per `set_voxels_batch` call. One extra `Option::is_some()`
  branch per `build_chunk_edit_window_from_world` call.
- **CPU memory size.** Same as Option A.2 (pre-allocated to full
  window) by default. Could shrink-to-fit on small machines via a
  config knob.
- **Memory peak.** Worst case ~1 GB shadow at 512-slot residency.
  Same as A.2.

### 4.8 Failure modes (Option B)

1. **First-edit-on-freshly-admitted-slot race.** Same as Option A.
   Mitigation: same.
2. **Eviction + stale shadow.** Same as Option A; the eviction
   handler must clear `slot_populated[slot]` so subsequent reads
   return None (= unresident, treated as empty).
3. **Forgetting to populate snapshot on a code path.** A new resource
   = a new place to forget to populate. Mitigation: a single owner
   (the readback system in `readback.rs`) writes; every other code
   path is read-only. Test surface: `streaming/composition_tests.rs`
   already covers the residency primitives; add a snapshot-population
   test that admits a segment, runs the readback, asserts the shadow
   matches the GPU buffer. (~+200 LOC of tests.)
4. **Cross-platform readback latency on WebGPU.** Same as Option A;
   the readback is shared infrastructure.
5. **Drift between snapshot and GPU.** Edits land on the GPU via
   `apply_chunk_change` etc., and on the snapshot via … nothing
   automatic. Mitigation: after the GPU dispatch lands, re-issue the
   readback for the edited slots → snapshot stays consistent. OR:
   apply the same edit to the snapshot in the CPU edit path before
   dispatch (= the CPU IS the source-of-truth for edits, GPU mirrors;
   matches C# semantics). **Recommend the latter** — the CPU
   `set_voxels_batch` ALREADY computes the new chunks/blocks/voxels
   words (the `new_blocks` array at `world/data.rs:791+`, the
   per-block hash-dedup at `:794+`). Writing the new values into
   the snapshot at the spatial address adds ~10 LOC and removes the
   drift concern entirely. **This decision is in scope for Phase 3
   impl, not Phase 2 design.**

---

## 5. Option C — GPU-side rebuild (delta-only edit records)

### 5.1 Approach

`set_voxels_batch` under streaming emits a delta list of per-voxel
edits rather than rebuilding the chunk window CPU-side. A new WGSL
entry point reads the GPU's existing chunk content, applies the
per-voxel deltas, writes back. The CPU mirror stays empty; the
WGSL is the rebuild authority.

```wgsl
// crates/bevy_naadf/src/assets/shaders/world_change.wgsl — NEW ENTRY POINT
//
// `apply_voxel_delta` — per-voxel-edit GPU dispatch. Reads the
// existing voxel pair from `voxels[spatial_addr]`, applies the
// new voxel half-word, writes back the merged pair.
//
// Bound at the same `construction_change_layout` (group 1) as the
// other apply passes; new binding 4 for the delta buffer.

@group(1) @binding(4)
var<storage, read> changed_voxel_deltas: array<vec2<u32>>;
// Layout: per-delta = (spatial_voxel_pair_idx, new_voxel_half_word_with_lo_hi_flag).

@compute @workgroup_size(64)
fn apply_voxel_delta(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.changed_voxel_delta_count) { return; }
    let delta = changed_voxel_deltas[gid.x];
    let spatial_pair_idx = delta.x;
    let new_half = delta.y & 0xFFFFu;
    let is_hi = (delta.y >> 16u) & 1u;

    let existing = voxels[spatial_pair_idx];
    var new_pair = existing;
    if (is_hi == 1u) {
        new_pair = (new_pair & 0x0000FFFFu) | (new_half << 16u);
    } else {
        new_pair = (new_pair & 0xFFFF0000u) | new_half;
    }
    voxels[spatial_pair_idx] = new_pair;
}
```

### 5.2 Bevy-side

`set_voxels_batch` under streaming becomes a delta-list emitter:

```rust
// world/data.rs:616+ — under streaming
let is_streaming = streaming::is_streaming(residency);
if is_streaming {
    // Build delta list: for each VoxelEdit, derive (spatial_pair_idx,
    // half_word_packed) and push into pending_edits.voxel_deltas.
    // No CPU rebuild; no chunks_cpu / blocks_cpu / voxels_cpu read.
    for &VoxelEdit { pos, ty } in edits {
        let chunk_pos = …;
        let voxel_in_chunk = …;
        let spatial_chunk_idx = streaming_chunk_index(chunk_pos, …)?;
        let voxel_pair_idx = spatial_chunk_idx
            * VOXEL_U32S_PER_CHUNK_BUDGETED
            + block_pos_flat * VOXEL_U32S_PER_BLOCK
            + voxel_pair_in_block;
        let half = encode_voxel_half(ty);
        pending_edits.voxel_deltas.push(VoxelDelta {
            spatial_pair_idx: voxel_pair_idx,
            half_word: half,
            is_hi: voxel_pair_in_block.is_odd(),
        });
    }
    return;
}
// Non-streaming — existing rebuild path verbatim.
… build_chunk_edit_window_from_world(…) …
```

### 5.3 Edit-records transport

A new GPU storage buffer `changed_voxel_deltas: array<vec2<u32>>`
gets uploaded via `RenderQueue::write_buffer` in
`extract_world_changes` from `pending_edits.voxel_deltas`. Dispatch
`apply_voxel_delta` with `(delta_count + 63) / 64` workgroups in
the `naadf_world_change_node`.

### 5.4 Symmetric READ-path fix

**Option C does NOT automatically fix the READ-path.** The
ray_traversal / get_voxel_type read path under streaming still needs
SOME source of chunks/blocks/voxels content to consult. The options
become:

- **C.1 — Ray-pick via GPU compute.** Add another WGSL entry point
  that takes (ray_origin, ray_dir, frame_id) and writes the hit
  result to a small staging buffer. CPU reads it back via the same
  readback state machine as A/B. This is a major architectural
  expansion — the editor's hover system runs every Update tick, so
  every-frame round-trip to GPU. Cost: ~60 Hz round-trips on a
  high-refresh-rate display. Complex; not recommended for the
  hover path (could work for click-only).
- **C.2 — Read path via WorldDataSnapshot anyway.** Option C
  combined with Option B's snapshot read path. The WRITE path goes
  through GPU deltas (no CPU rebuild); the READ path consults the
  snapshot. Two mechanisms; non-orthogonal.
- **C.3 — Accept that the editor's hover is non-functional under
  streaming and route ray-pick through a frame-1-lag GPU readback.**
  Cursor moves at frame N → ray dispatch on frame N → readback on
  frame N+3 → hover highlight on frame N+4. User-visible lag of
  ~70 ms at 60 fps. Possibly acceptable for click-to-paint; very
  bad UX for hover-highlight.

None of C.1 / C.2 / C.3 is clean. **The hard reality:** Option C
solves the WRITE-path elegantly but pushes the READ-path
unsolvable-by-itself. The original framing "C aligns with 'GPU is
source of truth'" is technically correct but the editor's CPU-side
expectations (frame-precise mouse-hover, no perceptible lag) don't
map onto a GPU-as-source-of-truth model without significant
restructuring of the editor.

### 5.5 W2 invariant

**PRESERVED for the WRITE path.** The CPU mirror stays empty.
However, see § 5.4 — if the READ path also stays CPU-side, the
fix is incomplete; if the READ path moves to GPU, the editor
restructures.

### 5.6 Per-file impact list (Option C)

- `crates/bevy_naadf/src/assets/shaders/world_change.wgsl` — new
  `apply_voxel_delta` entry point + new binding 4 for the delta
  buffer + new `changed_voxel_delta_count` field in
  `ConstructionParams`. ~+80 LOC WGSL.
- `crates/bevy_naadf/src/render/construction/world_change.rs` —
  new `apply_voxel_delta_pipeline` + dispatch in
  `naadf_world_change_node`. ~+50 LOC.
- `crates/bevy_naadf/src/render/construction/mod.rs` — new
  `changed_voxel_deltas: Option<Buffer>` field + sized allocation
  + binding entry. ~+30 LOC.
- `crates/bevy_naadf/src/aadf/edit.rs` — new
  `VoxelDelta { spatial_pair_idx, half_word, is_hi }` struct +
  helpers. ~+40 LOC.
- `crates/bevy_naadf/src/world/data.rs:616-975` — streaming branch
  that emits `voxel_deltas` instead of calling
  `build_chunk_edit_window_from_world`. ~+120 LOC.
- `crates/bevy_naadf/src/render/construction/extract.rs` — drain
  `pending_edits.voxel_deltas` into the staging buffer. ~+40 LOC.
- **PLUS** EITHER C.1's ray-pick GPU compute (~+300 LOC) OR C.2's
  WorldDataSnapshot (= Option B's ~+800-1200 LOC) OR C.3's lag-aware
  cursor-readback wiring (~+200 LOC).

**LOC estimate (excluding READ-path resolution):** ~+360 LOC. Adding
the READ-path resolution: ~+560 LOC (C.1) / ~+1560 LOC (C.2) /
~+560 LOC (C.3).

### 5.7 Performance characteristics (Option C)

- **WRITE-path per-edit cost.** Lower than A/B: no CPU rebuild
  (saves the 2048-u32 read + 2048-u32 write per chunk per edit).
  Just delta-list extend.
- **GPU dispatch cost per edit.** One extra dispatch
  (`apply_voxel_delta`) of `(delta_count + 63) / 64` workgroups.
  For a radius-10 sphere brush (~104 voxels per mixed chunk × 8
  chunks = ~832 voxels), 13 workgroups → microseconds.
- **CPU memory cost.** Tiny — `pending_edits.voxel_deltas` is
  per-frame, drained each frame. No persistent shadow.
- **Frame budget impact.** Negligible (no readback, no large CPU
  scan); BUT if the editor's READ path goes via C.1 or C.3 (GPU
  ray-pick), the round-trip is a fixed per-frame cost on the order
  of 0.5-1 ms.

### 5.8 Failure modes (Option C)

1. **GPU-side AADF drift.** `apply_voxel_delta` only writes the
   voxel word; the chunk's AADFs (computed by `apply_block_change`
   based on full-block content) don't refresh. Need a follow-up
   per-edit `apply_block_change` dispatch per touched block — but
   that requires the block_pos to be sent too. Adds complexity to
   the delta record.
2. **Command-order race.** If `apply_voxel_delta` runs before
   `apply_chunk_change` (the chunk state transition Empty → Mixed),
   the voxel write lands on an Empty chunk → wasted (or, worse,
   races with the chunk state). Mitigation: dispatch ordering pin
   per render_graph node, same as the existing dispatch chain.
3. **Debug visibility.** Edit records on the CPU are a Vec of
   per-voxel deltas — easy to inspect. Edit-record outcomes on the
   GPU are buried inside `voxels[]`. Without a debug readback,
   diagnosing a failing edit becomes "read back the chunk content
   and inspect" — same problem as
   `streaming-edit-w2/05-impl-fix.md` § 8.2 / § 8.4 / § 8.7 (the
   GPU-dispatch overwrite debugging). Mitigation: add a `--debug-
   voxel-delta` CLI flag that dumps each delta + the post-dispatch
   readback at that spatial address.
4. **Faithful-port-rule divergence is large.** C# does no
   per-voxel-delta GPU dispatch — the C# port is "CPU rebuild
   window, GPU apply." Option C is the largest deliberate
   divergence from C# of the three options. Approved per § 6.6 of
   `01-context.md`; documented as "WRITE-path semantics are
   intentionally divergent under streaming."

### 5.9 R26 page-table interaction

**Irrelevant.** GPU is the source of truth; the CPU never densifies;
the page-table data structure has nothing to manage. Per Step 4 Q&A:
"if C wins, R26 stays out."

---

## 6. Read-path symmetric fix per option

The audit (rows 8, S7) and § 4.4 above confirm: under each option,
the READ path (`ray_traversal` 4 touchpoints + `get_voxel_type`)
has to land coherently with the WRITE path. Summary:

| Option | READ path lands as |
|---|---|
| **A** | Same `chunks_cpu`/`blocks_cpu`/`voxels_cpu`, densified at spatial addresses. 4-touchpoint widening reads at spatial address (= `streaming_chunk_index(chunk_pos, …)`). `chunks_cpu.len()` guard reframes: under streaming, an in-window unresident chunk_pos returns sentinel (None / empty); a resident chunk_pos returns the densified content. |
| **B** | `WorldDataSnapshot` resource as primary read target under streaming. `ray_traversal` + `get_voxel_type` thread `Option<&WorldDataSnapshot>` and consult its `chunk_at_spatial` / `block_at_spatial` / `voxel_pair_at_spatial` methods. The 4 touchpoints widen with the residency-window-relative bounds (touchpoints #1-3) + the snapshot's `Option<u32>` return (touchpoint #4). |
| **C** | Pick: C.1 (GPU ray-pick — heavy refactor of editor system + per-frame round-trip), C.2 (snapshot anyway, = mostly Option B's surface plus the C delta-WGSL = larger total surface), or C.3 (lag-aware readback — bad hover UX). None clean. |

**Symmetry strength:** A and B both fix READ and WRITE through the
SAME data resource (Option A: the densified CPU mirror; Option B:
the snapshot). C fixes only WRITE; READ requires a separate
mechanism. **This is the load-bearing comparison axis.**

---

## 7. `is_streaming` SSoT + `world_size.rs` SSoT consumption per option

The approved divergences in `01-context.md` § 6.2 + § 6.3 land in
every option — the only variation is the consumer-site count.

**`Residency::is_streaming(&self) -> bool`** — method on
`streaming/residency.rs:65+`. Body verbatim: `self.window.capacity()
> 1`. Returns true under streaming.

**`streaming::is_streaming(opt: Option<&Residency>) -> bool`** —
free fn at `streaming/mod.rs:30+`. Body:
`opt.is_some_and(|r| r.is_streaming())`. For `Option<Res<Residency>>`
ergonomics.

**Consumer sites (first-time-landing for streaming-v2 — these are
the new gates that didn't exist on main):**

| Option | Consumer sites |
|---|---|
| **A** | (1) `world/data.rs::set_voxels_batch:~677-684` — `chunk_idx_flat` derivation branch. (2) `world/data.rs::ray_traversal:~326-399` — 4 touchpoint gates. (3) `world/data.rs::get_voxel_type:~528` — chunks_cpu guard. (4) `editor/tools.rs:54, 95` — brush_aabb / brush_chunk_aabb world-extent clamp gate. (5) `world/data.rs::set_chunks_uniform_batch:~1262` — same shape as set_voxels_batch. (6) `render/construction/readback.rs::populate_streaming_admission_mirror` — new admission readback gate. **6 consumer sites.** |
| **B** | Same 5 sites (1-5) above. Additionally: (6) `render/construction/readback.rs` — new readback site decides whether to write to `WorldData::*_cpu` or `WorldDataSnapshot::*_shadow` based on streaming. (7) `aadf/edit.rs::build_chunk_edit_window_from_world` — branches on `snapshot.is_some()`. **7 consumer sites.** |
| **C** | (1) `world/data.rs::set_voxels_batch` — streaming branch emits delta list, non-streaming uses rebuild. (2) Touchpoints 1-3 of `ray_traversal` (window-relative bounds). (3) `world/data.rs::get_voxel_type` — guard. (4) `editor/tools.rs:54, 95` — brush bounds. (5) `set_chunks_uniform_batch` — streaming branch. (6) `render/construction/world_change.rs::naadf_world_change_node` — dispatch `apply_voxel_delta` only when delta-buffer non-empty. **6 consumer sites**, plus C's READ-path resolver mechanism may add more. |

**`world_size.rs` SSoT** — `WORLD_SIZE_IN_SEGMENTS`,
`WORLD_SIZE_IN_CHUNKS`, `WORLD_SIZE_IN_VOXELS` consumed by all
options at:

- `streaming/residency.rs:37` (already SSoT-clean per audit row 21).
- `streaming/windowed_slot_map.rs:598+` (already SSoT-clean).
- `streaming/mod.rs:374, :381` (already SSoT-clean).
- All new options reference these via `crate::WORLD_SIZE_IN_SEGMENTS`
  etc.; no new sites needed.

R26 constants (`CHUNKS_PER_SLOT`, `BLOCKS_PER_CHUNK`,
`VOXEL_U32S_PER_CHUNK_BUDGETED`, `VOXEL_U32S_PER_BLOCK`) — re-add at
`lib.rs:~286-316` (matches old branch location). **All three options
need them**, even C (the delta record's `spatial_pair_idx` is derived
from them).

---

## 8. Comparison matrix — A vs B vs C

| Axis | Option A | Option B | Option C |
|---|---|---|---|
| **Fixes WRITE-path bug?** | Yes — rebuild reads from densified mirror | Yes — rebuild reads from snapshot | Yes — no rebuild; deltas on GPU |
| **Fixes READ-path symmetrically?** | Yes — same densified mirror | Yes — same snapshot | No (alone). C.1/C.2/C.3 stitched on after |
| **Bug-class regression-proofing** | Single-storage symmetric | Two-storage symmetric (snapshot vs CPU) | WRITE-only; READ orthogonal |
| **LOC (~)** | A.1: ~800-1200; A.2: ~900-1300; A.3 (+R26): ~1800-2400 | ~800-1200 | C alone: ~360; +READ resolver: ~560-1560 |
| **Files touched** | A.1: ~10; A.3: ~14 | ~12 | C alone: ~6; +READ: ~10-15 |
| **New WGSL?** | No | No | Yes (new entry point + new binding) |
| **Per-edit CPU cost** | Same as non-streaming | Same as non-streaming (+1 resource lookup) | Lower — no 2048-u32 rebuild |
| **Per-edit GPU cost** | Same as non-streaming | Same as non-streaming | +1 dispatch (`apply_voxel_delta`) |
| **Per-frame CPU readback cost** | Per-admission ~1-2 MiB/slot | Per-admission ~1-2 MiB/slot | None for WRITE; C.1/C.3 add per-frame readback for READ |
| **Memory peak (full residency)** | A.1: lazy ~437MB-1GB; A.2: ~1GB pre-alloc; A.3: ~100-500MB | ~1GB pre-alloc (same as A.2; tunable) | <50 MB (no shadow) |
| **Faithful-port-rule divergence** | Moderate — CPU mirror semantic changes (densifying) | Small — new resource; WorldData unchanged | Large — new GPU shader entry point; CPU edit semantics inverted |
| **Reversibility / blast radius** | Moderate — CPU-mirror semantic change touches many readers | Moderate — new resource easy to remove; readers still need rework | Larger — WGSL changes (validation), schedule changes; harder to revert mid-Phase-3 |
| **Future maintenance burden** | High if A.1 lazy-extend stays (S5 footgun); medium if A.2 or A.3 | Medium — extra resource type to maintain; clear ownership | High WGSL-side (per-edit GPU dispatch); high editor-side (READ path orthogonal) |
| **R26 page-table interaction** | If A.3, R26 IN scope this orchestration (~+600-1200 LOC) | Defer to follow-up | Irrelevant |
| **S5 memory time-bomb** | Load-bearing concern (A.1 only) | Same cost as A.2; explicit + named | Avoided |
| **Adoption of GPU readback infrastructure** | Reuses + extends existing one-shot path (`readback.rs:136`) | Reuses + extends existing one-shot path (writes to different resource) | None — no per-admission readback needed |
| **Debug visibility** | High — CPU mirror is inspectable | High — snapshot is inspectable + named | Low without explicit GPU debug-readback path |
| **Interaction with C# port** | C# has a dense CPU mirror; A is conceptually closer to C# (densified per-window) | C# has no equivalent; B is a Bevy-shaped addition | C# has no equivalent; C is the largest divergence |
| **Cross-platform readback latency (web)** | Inherits the existing state machine's 5-10 frame web latency | Same | Avoided for WRITE; READ path may inherit it |

---

## 9. Recommendation

**Recommend Option B (snapshot resource).**

### 9.1 Paragraph 1 — why B over A

Option A densifies `WorldData::{chunks_cpu, blocks_cpu, voxels_cpu}`
to make the streaming reads work. This is conceptually closer to C#
(which has a single dense CPU mirror), but it **conflates two
addressing schemes inside a single resource**: under non-streaming
the same Vec is indexed by flat world chunk-pos; under streaming it
indexes by R26 slot-major spatial chunk-pos. The audit's § B
("two addressing schemes coexisting in the same module") names this
exactly. Each option has to choose: separate the two schemes (B), or
overload the storage (A). The W2 invariant statement
("CPU mirror stays empty under streaming") was written **because**
the original W2 design recognized this conflation was untenable and
solved it by making the streaming case empty. Option A walks back
that decision — re-conflating, with the additional contract that
"densifying happens lazily via GPU readback." This makes
`WorldData::*_cpu` carry an unstated typestate: "indexed flat under
non-streaming, indexed by R26 under streaming, populated EMPTY at
non-resident slots, populated from GPU readback for resident slots."
Every future reader has to know this. Every future writer has to
know this. Option B encodes the typestate in the resource type
itself — `WorldData::*_cpu` keeps its narrow C#-faithful meaning,
`WorldDataSnapshot::*_shadow` is the streaming-only sibling. One
resource, one meaning, no overloading. Five years from now, when a
new agent looks at `chunks_cpu` and the streaming preset is
running, they don't need to know the densification contract — the
streaming consumer is somewhere else, named explicitly.

### 9.2 Paragraph 2 — why B over C

Option C is the cleanest solution to **just the WRITE-path** but it
leaves the READ-path unsolved. The READ-path is not separable — the
editor's cursor hover system fires every Update tick, and an
every-frame GPU round-trip for the ray-pick is either an
architectural restructure (C.1) or a perceptible lag (C.3) or it
silently re-introduces a separate CPU shadow (C.2 = "Option B
anyway"). The faithful-port rule is one factor; the user's
moment-to-moment editor experience is another. **A 70-ms hover lag is
visible.** The R26 page-table avoidance under C is a real cost-saver
(no ~1 GB CPU buffer), but the COST has to land somewhere — either
in editor restructure (a multi-orchestration project) or in user
experience. Option B accepts the ~1 GB peak and gives the editor
its cursor responsiveness back. The shadow can be downsized later
if memory is the binding concern (HashMap variant, page-table
shrink-to-fit, eviction-aware pruning). Option C also requires
new WGSL infrastructure (a new compute pipeline, new binding,
new dispatch) — the `world_change.wgsl` family is already 5+ entry
points, validation of which is tested via the existing test suite;
adding a 6th amplifies cross-entry-point dispatch ordering complexity
(`streaming-edit-w2/05-impl-fix.md` § 8.2 / 8.7 already named GPU
dispatch ordering as an existing concern). Option B reuses the
existing readback state machine (`readback.rs:136`) — the
infrastructure exists, is debugged, has cross-platform handling
(web vs native), and just needs an additional consumer (the
snapshot resource). **Building on tested infrastructure beats
adding tested infrastructure.**

### 9.3 The case against the recommendation

The strongest case for **A** is: "C# does this with a single dense
CPU mirror; the faithful-port rule says match C#." That's true, but
the W2 design — which is faithful to the C# port in spirit — explicitly
deviated by choosing "CPU mirror stays empty under streaming." So
the existing tree has already accepted that this is a deliberate
Bevy-side decision; the choice is which Bevy-side decision lands.
The strongest case for **C** is "GPU is the source of truth — match
the streaming architecture's stated direction." That's true for
WRITE; the READ-path is the broken half, and it doesn't get solved
without significant editor restructuring. Option B is the
"mostly-faithful" choice that takes the WRITE-path correctness AND
the READ-path correctness AND the user-experience correctness, at
the cost of a ~1 GB CPU shadow that can be sized down later.

### 9.4 Confidence

**Medium-high.** The factors are well-understood and the
infrastructure exists. The single largest uncertainty is whether
the readback-per-admission cross-frame latency (3+ frames on native,
5-10 frames on web per the existing state machine's docblock) is
visible during fast camera motion that crosses segments rapidly.
Mitigation: existing residency walkback gates (`farlands-walkback`)
already exercise rapid segment-crossings; Phase 3b/d's gate tests
will validate.

---

## 10. Phase 3 staging implications (under Option B)

The Phase 1 port-surface mapping (`02-port-surface.md` § 8)
proposed:

```
3a — WGSL widening + bind group + lib.rs plumbing
3b — streaming/* module + GridPreset::ProceduralStreaming install
3c — Editor brush plumbing + WorldData widening (READ side)
3d — WRITE-path semantics (S1 choice) + remaining streaming e2e gates
```

Under Option B, the staging refines to:

```
3a — WGSL widening + bind group + R26 lib.rs constants + StreamingPlugin stub
      • Adds binding 8 to construction_world_layout (window_indirection)
      • Adds streaming_chunk_index_{wc,bc,cc} + streaming_chunk_index/_load
      • Adds streaming_active uniform field
      • Lands assets/shaders/noise_*.wgsl + R26 lib.rs constants
      • Stubs StreamingPlugin (empty Plugin impl) + Residency::is_streaming
      • Re-adds W2 invariant docblock at extract.rs:~80-90 (verbatim — invariant preserved)

3b — streaming/* module + GridPreset::ProceduralStreaming install +
      WorldDataSnapshot resource scaffold
      • Lands all 10 streaming/*.rs files
      • Adds GridPreset::ProceduralStreaming + install_procedural_streaming_world
      • Adds WorldDataSnapshot resource (empty) + ResMut access wiring
      • Wires StreamingPlugin (residency_driver + extract + upload_window_indirection)
      • Validates via streaming_window e2e gate

3c — Per-admission GPU→CPU readback to WorldDataSnapshot + Editor brush
      plumbing + READ-side WorldData widening
      • Extends readback.rs:136 with per-admission state machine writing to
        WorldDataSnapshot::*_shadow
      • Threads Option<&WorldDataSnapshot> through ray_traversal +
        get_voxel_type
      • Widens 4 touchpoints in ray_traversal (window-relative bounds +
        snapshot-consult)
      • Threads Option<&Residency> + Option<&WorldDataSnapshot> through
        editor brush helpers
      • Extracts pick_and_dispatch_brush pure helper
      • Lands streaming_mouse_pick e2e gate

3d — WRITE-path: snapshot consultation in build_chunk_edit_window_from_world +
      WorldData::set_voxels_batch streaming branch + remaining streaming
      e2e gates
      • build_chunk_edit_window_from_world gains Option<&WorldDataSnapshot> +
        chunk_idx_spatial parameters; reads from snapshot under streaming
      • set_voxels_batch's chunk_idx_flat computation branches on streaming
        (mirrors old branch's :835-870 logic, but reads/writes to snapshot
        instead of *_cpu under streaming)
      • set_chunks_uniform_batch same shape
      • Optional: write-through to snapshot in CPU edit path (avoids the
        post-dispatch readback for the just-edited slot per § 4.8.5)
      • Lands streaming_edit + streaming_multi_edit + streaming_aadf_parity +
        remaining e2e gates
```

**Order changes vs Phase 1's proposal:**

- 3a + 3b are unchanged.
- **3c now includes the per-admission readback AND the READ-side
  widening**, because Option B's READ path needs the snapshot
  populated. Previously this was deferred to 3d. Net: 3c grows by
  ~200-300 LOC.
- **3d is now just the WRITE-path consultation of the snapshot**,
  plus the e2e gates. Previously this was the lion's share of the
  work; now it's smaller.

**Blocking/unblocking impact:**

- 3c unblocks 3d via the snapshot resource being populated.
- 3a unblocks 3b (binding 8 exists).
- 3b unblocks 3c (streaming/* + WorldDataSnapshot exist).
- 3d is the smallest sub-phase under Option B; the streaming_edit
  e2e gate's post-edit content-decode assertion lands here.

**S2 secondary suspect (`compute_change_groups` flat indexing) lands
in Phase 3c follow-up** (audit row 10) — unchanged from Phase 1's
proposal.

**`pick_and_dispatch_brush` extraction lands in 3c** (approved
divergence § 6.4) — unchanged.

---

## 11. Decisions & rejected alternatives (within Option B)

1. **Pre-allocate snapshot to full residency-window capacity vs
   lazy-grow `Vec<u32>`.**
   - **Chose:** Pre-allocate. At `WorldDataSnapshot::new(max_slot_count)`,
     allocate `chunks_shadow = vec![0xFFFF_FFFF; max_slot_count *
     CHUNKS_PER_SLOT]`, `blocks_shadow = vec![0; max_slot_count *
     CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK]`, etc.
   - **Rejected:** Lazy-grow. Per audit § S5, lazy-grow at spatial
     offset triggers the S5 memory time-bomb; the spatial offsets
     are at slot-index granularity (= ~64K stride between slots),
     so the first slot at index N stretches the Vec to N×stride
     length regardless of usage. Worst case identical to pre-alloc;
     mid-case unpredictable.
   - **Would flip if:** the user's machine has <2 GB RAM available
     for the streaming-v2 process — then HashMap variant (~100-200 MB
     working set) becomes necessary.

2. **Write-through on CPU edit path vs post-dispatch readback for
   keeping snapshot consistent with GPU.**
   - **Chose:** Write-through. The CPU edit path already computes
     the new chunk/block/voxel words inside `set_voxels_batch` (e.g.
     `new_blocks` at `world/data.rs:791+`, the `final_voxel_ptr`
     loop). Writing these into the snapshot at the spatial address
     adds ~10 LOC and removes the drift concern entirely.
   - **Rejected:** Post-dispatch readback. Adds an extra readback
     cycle per edit (3+ frames latency); the GPU `apply_block_change`
     does AADF re-computation that the CPU path doesn't mirror
     exactly, so a strict GPU↔snapshot consistency check would fail
     on the AADF bits — but the snapshot only needs CONTENT
     consistency (state + payload + pointer), not AADF
     consistency, so write-through is correct.
   - **Would flip if:** a future divergence emerges between CPU
     edit computation and GPU `apply_voxel_change` output (e.g. a
     CPU bug that mis-computes a payload). In that case the
     post-dispatch readback would be the canonical source. Mitigation:
     unit-test the CPU edit math (extends the existing
     `composition_tests.rs` surface).

3. **Snapshot as a Bevy `Resource` vs as a field on `WorldData`.**
   - **Chose:** Bevy `Resource`. Clean ownership: the readback
     system writes; everyone else reads via `Res<WorldDataSnapshot>`.
   - **Rejected:** Field on `WorldData`. Re-conflates the two
     addressing schemes inside the same type. Defeats Option B's
     core architectural argument.
   - **Would flip if:** the borrow-checker friction of
     `Res<WorldDataSnapshot>` + `ResMut<WorldData>` in
     `set_voxels_batch` becomes a code-smell — but the Bevy system-
     param model handles this cleanly (`Res<>` for snapshot,
     `ResMut<>` for WorldData; orthogonal access; standard Bevy
     idiom).

4. **Snapshot named `WorldDataSnapshot` vs `StreamingResidentMirror`
   vs `GpuShadow`.**
   - **Chose:** `WorldDataSnapshot`. Reads-near `WorldData`; signals
     "this is the shadow of WorldData under streaming."
   - **Rejected:** `StreamingResidentMirror`. Verbose; less aligned
     with "snapshot" terminology used in the prior orchestration's
     direction-D framing (`streaming-edit-mousepaint/03-gate-
     hardening.md` § 1).
   - **Rejected:** `GpuShadow`. Misleading — the snapshot is CPU-
     side; only its contents mirror GPU.
   - **Would flip if:** Phase 3 implementor picks a different
     name. Trivial rename.

5. **Whether to also include AADF bits in the snapshot, or
   content-only.**
   - **Chose:** Content + AADF bits. The snapshot is a 1:1
     readback of the GPU buffer per slot. AADFs are part of the
     u32 representation of each chunk/block/voxel; pulling them
     out would require post-processing.
   - **Rejected:** Content-only. Would save ~12 bits per chunk per
     block per voxel — meaningful only if memory is the binding
     constraint; not the case under pre-alloc at 1GB peak.
   - **Would flip if:** Phase 3b memory measurements show the snapshot
     dominates the process footprint. Even then, AADFs are
     interleaved with payload bits and separating them is
     architecturally larger.

6. **Per-admission readback throughput.**
   - **Chose:** One admission per frame (extend the existing
     `populate_cpu_mirror_from_gpu_producer` state machine to handle
     a per-admission queue, drained one-per-frame).
   - **Rejected:** All admissions in parallel via multiple state
     machines. Adds resource bookkeeping; the existing one-shot
     state machine is single-staged.
   - **Would flip if:** the residency walkback admits 5+ segments
     in one frame (rapid camera motion at high speed) and the
     one-per-frame drain falls behind. Mitigation: parallelism
     scaling lands as a Phase 3c follow-up if the e2e gate
     observes lag.

7. **Whether to drop the `chunk_idx_flat` from the
   `build_chunk_edit_window_from_world` signature under Option B.**
   - **Chose:** Keep `chunk_idx_flat` AND add `chunk_idx_spatial`
     + `Option<&WorldDataSnapshot>`. The non-streaming path is
     unchanged.
   - **Rejected:** Drop `chunk_idx_flat` entirely; always use
     spatial. Under non-streaming the snapshot resource is None;
     the fn would have nothing to read from. Could compute the
     "spatial" address on non-streaming via flat→spatial trivially
     (they coincide when `window.capacity() <= 1`), but the
     mental-model overhead isn't worth the simplification.
   - **Would flip if:** Phase 3 implementor finds the dual-param
     signature ugly and the non-streaming SCA returns spatial =
     flat anyway. Pure ergonomic call.

---

## 12. Assumptions made

1. **Bevy 0.19+ `Res<WorldDataSnapshot>` + `ResMut<WorldData>` access
   in the same system param tuple is friction-free.** Standard Bevy
   idiom; no verification beyond grep'ing other `apply_edit_tool`
   bodies that mix Res + ResMut. If borrow-checker friction surfaces,
   Phase 3c implementor pivots to a runtime
   `world.get_resource::<WorldDataSnapshot>()` access pattern (same
   cost; slightly worse ergonomics).

2. **The existing one-shot readback state machine at `readback.rs:136`
   is extensible to per-admission.** Verified by reading
   `readback.rs:136-219` — the state machine uses a
   `cpu_mirror_readback: ReadbackState` field on `ConstructionGpu`
   that holds a single set of staging buffers + atomic flags. To
   support N admissions per frame, extend `ReadbackState` to a
   `VecDeque<ReadbackJob>` where each `ReadbackJob` holds its own
   staging buffer + atomic. Per-frame: drain one completed job +
   start one new job from `Residency::admissions_this_frame()`.
   Roughly +150-200 LOC in `readback.rs`.

3. **The streaming-v2 `Residency` resource exposes
   `admissions_this_frame()` and an eviction-iterator equivalent.**
   Not directly verified on the OLD branch — assumed based on
   `streaming/residency.rs:65+` being the WindowedSlotMap owner and
   the audit's row 1 / row 4 references. Phase 3b implementor verifies
   on landing the streaming module; if the API needs extension, that's
   a 1-line addition.

4. **`naadf_gpu_producer_node` runs reliably **before** the
   admission-readback in the same frame.** The readback fires on
   admission AFTER the GPU producer has populated the slot. Bevy
   render-graph ordering normally guarantees this, but cross-system
   ordering between `naadf_gpu_producer_node` (render world) and
   the snapshot-readback (extract schedule) needs a `.before()`
   dependency or `RenderGraph::add_node_edge`. Phase 3c implementor
   verifies the ordering with a `cargo test --workspace --lib` pass.

5. **Per-admission readback at 1-2 MiB/slot does not exceed
   per-frame GPU budget on the WebGPU target.** The existing
   one-shot readback at ~32 MiB transfers in ~10-20 ms per the
   `readback.rs:120-125` docblock; per-admission at 1-2 MiB transfers
   should be ~1 ms on native. WebGPU is the unknown — the existing
   state machine's docblock notes "no `Device::poll(wait_indefinitely)`
   on WebGPU; the JS event loop drives callbacks." Verify in Phase 3c.

6. **R26 constants `CHUNKS_PER_SLOT = 4096`, `BLOCKS_PER_CHUNK = 64`,
   `VOXEL_U32S_PER_CHUNK_BUDGETED = 64`, `VOXEL_U32S_PER_BLOCK = 32`
   are the canonical values used by the streaming branch's WGSL.**
   Verified against `streaming-world/crates/bevy_naadf/src/lib.rs:280-316`
   + matching old branch's `streaming/residency.rs:37`. The
   constants are SSoT-stable across the streaming-world worktree;
   re-adding them on streaming-v2 at `lib.rs:~286-316` is mechanical.

7. **The W2 invariant statement at the new
   `render/construction/extract.rs:~80-90` docblock is stable —
   Option B does not modify it.** "CPU mirror stays empty under
   streaming" stays verbatim. The `WorldDataSnapshot` is a sibling
   resource; the docblock can note "see also `streaming/snapshot.rs::WorldDataSnapshot`
   for the streaming-only read source."

8. **The `pending_edits.batches` drain in `extract_world_changes`
   does NOT need streaming-awareness changes under Option B.** The
   edit batch CONTENT (changed_chunks, changed_blocks, changed_voxels)
   is computed by `set_voxels_batch` against the correctly-populated
   snapshot under streaming → the GPU dispatch lands at the right
   spatial address verbatim. No changes to the WGSL apply passes;
   no changes to `world_change.wgsl`. (This is Option B's biggest
   architectural win over Option C — the GPU pipeline is unchanged.)

9. **Old branch's `set_chunks_uniform_batch` streaming branch at
   `world/data.rs:1237-1330` carries the same shape — landing the
   same fix.** Verified by Read of the old branch (`:1237-1330`
   per audit row 9). Under Option B the uniform-fill path can write
   directly to both `WorldData::chunks_cpu` (where applicable for
   non-streaming) AND `WorldDataSnapshot::chunks_shadow` (under
   streaming) — write-through pattern from § 11 Decision 2.

10. **The READ path's failure mode under unresident chunks** (i.e.,
    a ray that crosses outside the resident window) **is
    "return None" or "step past via DDA" — design canon TBD.** The
    old branch's `streaming-edit-mousepaint/00-reuse-audit.md` § A
    explicitly raises this question ("page-fault = step past, not
    abort"). Phase 3c picks; my recommendation is "step past via
    DDA" matches "infinite world from camera" semantics.

---

## 13. Side notes / observations / complaints

### S1. The "the brief assumes my recommendation aligns with what was paused" warning

The brief's framing — "Option C aligns with the 'GPU is source of
truth' framing from the prior orchestration's investigation" — is a
true statement about the prior framing, but the prior framing was
**not the decision the prior orchestration reached.** The paused
Phase A pivot from `streaming-edit-mousepaint/03-gate-hardening.md`
ended with the orchestrator dispatching a Phase B fix that **did
not happen** because the orchestration paused. The pause was for
the user to pick. The three options were enumerated; the user
saved them for a future architect decision (this one). My read of
the side-notes there is that the Phase A agent flagged Option C as
*structurally cleanest* but didn't recommend it — they recommended
the orchestrator weigh against Phase 1's direction-D. The brief
re-frames this as "C aligns" which subtly steers toward C; I read
the prior side-notes carefully and don't see C as the recommended
direction the prior orchestration reached. **I picked B against the
implicit brief steering**, on the merits laid out in § 9.

### S2. The S5 memory time-bomb is real but solvable under B

The old branch's `voxels_cpu` grew to ~437 MB on first mixed-chunk
edit at offset ~109M because the lazy-extend pattern stretches to
the spatial-pointer address. Under Option B with pre-allocated
shadow at `max_slot_count * stride`, the WORST CASE is identical to
the pre-alloc cost (~1 GB at default residency). If memory is a
real constraint, Phase 3 can substitute a `HashMap<u32, ChunkContent>`
or page-table sparse-pointer structure — but the API to
`build_chunk_edit_window_from_world` remains
`Option<&WorldDataSnapshot>`, so the data structure swap is
internal to `WorldDataSnapshot` and doesn't ripple. **The R26
page-table is the right data structure for the shrink-to-fit
variant**; defer it per Step 4 Q&A.

### S3. There's a structural improvement Option B unlocks that Option A doesn't

If `WorldDataSnapshot` is its own resource, the test surface for the
streaming WRITE path becomes:

```rust
let snap = WorldDataSnapshot::new(MAX_SLOTS);
populate_synthetic_resident_segment(&mut snap, slot_idx, segment_pos);
let world_data = WorldData::empty_streaming();
let editor = EditorState::default();
let edits = vec![…];
let mut wd = world_data.clone();
wd.set_voxels_batch(&edits, Some(&snap), Some(&residency));
assert_eq!(wd.pending_edits.batches[0].changed_voxels, …);
```

This is a unit-test pattern that exercises the WRITE-path against
a synthetic snapshot WITHOUT booting a full streaming residency +
GPU producer + readback chain. Massive testability win. Option A
can't do this without populating `WorldData::*_cpu` to ~1 GB
in-memory — too expensive for a unit test. **Option B gives us a
clean primitive-test surface for the WRITE-path bug**, which the
prior orchestration was missing per audit § D ("no e2e gate
observes `last_hover_hit`"). Add a unit test in
`world/data.rs` tests module that:
- Sets up a 1-slot snapshot with synthetic resident segment content.
- Issues a mixed-chunk brush via `set_voxels_batch`.
- Asserts the emitted `changed_voxels` carries the CORRECT pre-edit
  payload (not all-zeros).
- This test catches the bug class regression in <100 LOC.

### S4. The "first-edit-on-freshly-admitted-slot race" is a class of bugs not unique to streaming-v2

The race is: cursor click → ray_traversal → set_voxels_batch fires
BEFORE the per-admission readback resolves → snapshot at that slot
is empty → bug recurs. The mitigation is "queue brushes 1-2 frames
on freshly-admitted slots." This is a general pattern in the
streaming preset — anytime the residency window shifts (walkback),
freshly-admitted segments have an N-frame transient where reads
are stale. The streaming primitives already encode this latency
budget (`STREAMING_EDIT_WARMUP_FRAMES = 200` per
`streaming-edit-mousepaint/03-gate-hardening.md` § "Wall-clock");
the brush-vs-readback race is bounded by this same warmup. **Not a
new bug class; bounded by the existing warmup window.**

### S5. The R26 page-table is unfinished design canon

The audit row 22 marks R26 BORDERLINE → defer. I read it as: under
Option B the page-table can defer as a `WorldDataSnapshot` storage
strategy choice (Vec → page-table) without rippling to readers.
**Under Option A the page-table CAN'T defer cleanly** because A
densifies `WorldData::*_cpu` directly — any later switch to a
page-table data structure changes the readers' assumptions. Option
B's resource-typed isolation lets R26 defer to a later orchestration
genuinely; Option A's deferral is more theoretical.

### S6. Option C might still be the right long-term direction

If the project later adopts a "render-world owns world state, main-
world is presentation-only" architecture (modern GPU-driven scene
graphs do this), Option C's GPU-as-source-of-truth would be the
right home for streaming WRITE semantics. But that's a much larger
restructure than streaming-v2's scope. **Option B is the right
NEAR-term decision; the architecture stays compatible with a
future C-style migration** (the snapshot resource could be
replaced by GPU readback when the editor restructures).

### S7. The vigilance preamble for CG work caught one inaccuracy in the brief

The brief cites the bug at "NEW `world/data.rs:712-718` (parallel) +
`:735-740` (serial)". Verified by Read — accurate, BUT:

- Line 712-718 is just the `s.spawn(async move { … })` arm body
  containing the call. The actual call is on `:712` -> `:718`. The
  `chunks_cpu_ro` / `blocks_cpu_ro` / `voxels_cpu_ro` slice
  declarations are at `:702-704`. The `chunk_idx` itself is computed
  at `:677-684` for both branches.

- The brief says "the audit caught a brief inaccuracy" but the
  current brief's references are clean. The Phase 0 audit DID catch
  the brief inaccuracy on instamat per audit § CC-2; the current
  brief is materially correct.

Worth flagging because in my pass I had to re-trace the parallel
spawn structure to be sure I understood what `chunks_cpu_ro` refers
to. The function body is dense; line refs to the call sites alone
under-specify the bug — the load-bearing fact is **what data the
call reads from**, which is the borrowed slice declarations at
`:702-704`.

### S8. Foundation feels right

The audit + Phase 1 port-surface mapping concluded foundation isn't
rotten. I concur. The bug is narrow, well-localized, and three
options exist that each fix it cleanly without rebuilding the
foundation. Under Option B, the fix is "add a resource, populate it
on admission, consume it on the read+write side" — additive, no
breaking changes. **No restructure-the-foundation pivot
recommended.**

### S9. The streaming-edit-w2 § 8.2/8.4/8.7 GPU dispatch overwrite — out of scope, but worth flagging

The old `streaming-edit-w2/05-impl-fix.md` § 8.2/8.4/8.7 named a
GPU-dispatch overwrite where the brush's content lands on the GPU,
gets recomputed-as-empty-AADF by `apply_voxel_change`, and ends
up wrong post-dispatch. Out of scope per `01-context.md` § 8
("Do NOT chase W2 GPU-dispatch overwrite"). My read: under Option
B, IF the bug recurs after the snapshot fix lands, it would manifest
as "brushed voxels still wrong post-dispatch even though the
snapshot read is correct" — and the existing W2 GPU-dispatch
suspicion becomes load-bearing again. **Phase 4 regression gate
will catch this**; if it fires, re-open § 8.2/8.4/8.7. If not,
the brief's assertion that the W2 GPU dispatch concern "may already
be moot post-refactor" holds.

### S10. The user-experience criterion is implicit in the brief

The brief asks for "performance/memory/correctness tradeoff
analysis." Correctness is mentioned; user experience (editor
responsiveness, hover lag, click-to-paint latency) is not. **I
folded UX into the recommendation reasoning** — § 9.2 specifically.
If the user reads this and disagrees that UX is in scope, the
Option C case re-strengthens. Surfacing this as a side-note so the
user's hard-gate decision can override.

### S11. Subjective — Option B is the boring/safe answer

I picked B partly because it's the lowest-risk option that fixes
the bug. A is more "C#-faithful but with hidden semantics
overloading." C is more "architecturally pure for streaming but
incomplete for editors." B is "pragmatic, additive, separates
concerns." If the user values architectural purity over near-term
correctness, C with a phased C.2 (= "Option C + Option B's snapshot
for READ") is a third path — but the LOC ledger is the worst of
all worlds (largest total). My read: BoringSafePragmatic > pure
architectural maximalism, for a streaming-reapply orchestration
where the foundation already paid the W2/D-refactor's
architectural-cleanup cost. **The cleanup happened; now ship the
fix.**

### S12. The "snapshot resource" name is doing a lot of work

`WorldDataSnapshot` is the name I picked but it's not load-bearing
— Phase 3 can pick any name. Other names considered: `StreamingResidentMirror`,
`ResidentChunksShadow`, `GpuMirroredWorldState`,
`StreamingWorldShadow`. I'd refresh-name in Phase 3 if a better
one emerges. The architectural decision is "a separate resource
typed for streaming-only consumers" — the name is colour.

### S13. There's a follow-up question for the user

Under Option B, the snapshot is populated by GPU→CPU readback on
admission. If the user PREFERS a write-through-from-CPU model
(snapshot is written by the CPU edit path, not by GPU readback —
matches the C# model better, and avoids the readback latency), the
design changes shape: § 4.2's readback story is replaced by
"CPU `set_voxels_batch` writes both `WorldData::*_cpu` and
`WorldDataSnapshot::*_shadow` from the same brush computation."
This is a structurally cleaner option but it requires bootstrap
content (the noise-generated terrain for unedited resident chunks)
from somewhere — and the only source is the GPU producer's noise
dispatch. So the readback still has to happen for the initial
snapshot fill, even if subsequent edits go write-through. **Net:
hybrid model. Worth surfacing to Phase 3 implementor as a § 11
Decision 2 follow-up.**

---

**END OF DESIGN.**

Phase 3 dispatches start with this document + the Phase 1 port-
surface table + the Phase 0 audit. Under the user's hard-gate
selection of A/B/C, the Phase 3 staging in § 10 (or its A/C
analogues) becomes load-bearing.
