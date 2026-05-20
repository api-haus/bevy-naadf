# streaming-edit-w2 — diagnosis (read-only)

**Phase:** diagnose-first. **Worktree:**
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`. **Branch:**
`feat/streaming-world` @ `3b784fe`.

This dispatch is **read-only**. No code edited, no build run, no tests run,
no gate run. The deliverable is a hypothesis enumeration with file:line
citations; the orchestrator decides what to dispatch next.

The prior impl agent's self-diagnosis ("`apply_voxel_change` dropped/
overwritten under streaming") is treated as one hypothesis among several
and weighted on its merits, not on its proximity to the prior agent's
last action.

---

## 1. Symptom restated

**Gate:** `--gate streaming-edit` (the new content-decode gate the
impl-gate dispatch authored at `crates/bevy_naadf/src/e2e/streaming_edit.rs`).

**Pre-fix FAIL (from `04-impl-gate.md` round 3):** "block at spatial
address 56101184 did NOT change state across the brush (pre state = 0,
post state = 0)". CPU produced ZERO edit records (sphere_brush returned
"batches 0, changed_chunks 0, changed_blocks 0, changed_voxels 0"). The
brush silently no-op'd because the streaming-vs-non-streaming bounds
checks in `brush_chunk_aabb` / `brush_aabb` / `set_voxels_batch`
(`crates/bevy_naadf/src/editor/tools.rs:48-124`,
`crates/bevy_naadf/src/world/data.rs:797, 867`) clamped the brush AABB
to `[0, size_in_chunks-1]` and the bounds check at `chunk_idx <
self.chunks_cpu.len()` dropped every edit (empty CPU mirror on streaming).

**Post-fix FAIL (from `05-impl-fix.md` § 4, the failure under
investigation):** "decoded voxel at spatial address 23071040
(block_spatial 23071040, voxel_pair_u32 0x0cc10cc4, voxel_half 0x0cc4,
is_high false) is NOT the placed brush type. Expected full_flag = 1 +
payload = 1; got full_flag = false + payload = 3268."

**The block state DID change** at the brush's spatial address (pre=0,
post=2 = CHILD) — the assertion progressed past the first check at
`crates/bevy_naadf/src/e2e/streaming_edit.rs:1216-1231` and entered the
voxel-decode branch at `:1236-1267`. The voxel at the same address
shows `0x0cc10cc4` (Empty voxel half + recomputed AADF), NOT
`0x80018001` (full voxel + type 1, the brush content).

**Decoded address chain (verified against `streaming_edit.rs:1059-1196`):**

- `brush_world_voxel = [52048, 288, 2048]` (line 1085).
- `chunk_pos = [3253, 18, 128]` (line 1086-1090).
- `world_seg = [203, 1, 8]` (line 1102-1106; verified by Read).
- `post_warm_origin` read from the static latch (line 1107-1108).
- `local_seg = [8, 1, 8]` (assuming post_warm_origin = IVec3(195, 0, 0)).
- `pack = 280` (line 1141; computed as `8 + 1*16 + 8*32`).
- `slot` read from `post_indir[280]` (line 1153) — in the impl-fix
  run, `slot = 88` (derived below).
- `chunk_in_seg_idx = 5 + 32 + 0 = 37` (line 1167-1169; `chunk_pos %
  16`).
- `chunk_idx_spatial = slot * 4096 + 37` (line 1170).
- `block_pos_flat = 0` (line 1178-1179; `(brush_world_voxel % 16) /
  4`).
- `voxel_pair = 0` (line 1187; voxel_in_block 0 / 2).
- `block_spatial = voxel_spatial = chunk_idx_spatial * 64 + 0`
  (line 1190-1195; with block_pos_flat = 0 they coincide).

For `block_spatial = 23071040`: `chunk_idx_spatial = 23071040 / 64 =
360485`; `slot = (360485 - 37) / 4096 = 88`. (Verified by hand.)

**The brush IS landing some pixels** — the post-PNG file size differs by
17% from the pre-PNG (`05-impl-fix.md` § 6). So edits ARE reaching the
GPU; just not the expected ones at the expected addresses.

---

## 2. Pipeline map — GPU writes that touch the symptom's spatial address

End-to-end map of every GPU compute pass that could write to
`voxels[23071040..23071040+32]` (the 32-u32 voxel block at
`chunk_idx_spatial = 360485, block_pos_flat = 0`).

### 2.1 Per-segment producer chain — `naadf_gpu_producer_node`

File: `crates/bevy_naadf/src/render/construction/mod.rs:2851-…`
(function definition; streaming branch at `:3121-…`).

Fires once per `Residency.admissions_this_frame` entry (capped at
`max_segments_per_frame = 4`). For each admitted `(world_seg, slot,
gen)` triple, dispatches the following on a per-segment encoder
(verified at `mod.rs:3247-3455`):

| # | Pass | Workgroups | What it writes |
|---|---|---|---|
| 1 | `noise_terrain` (compute_pipeline at `mod.rs:3045`) | `group_size_in_chunks = (16,16,16)` | `segment_voxel_buffer[group_index * 2048 + ...]` — raw voxel pairs (intermediate storage; the W5 producer's segment-scratch) |
| 2 | `chunk_calc::calc_block_from_raw_data` (`chunk_calc.wgsl:366-510`) | `(16,16,16)` | (a) chunks_buffer[chunk_idx] via `streaming_chunk_index_cc(chunk_pos)` → `chunks[chunk_idx]` (line 478-480); (b) blocks_buffer per spatial: `blocks[chunk_idx * 64 + local_index]` (line 496); (c) voxels_buffer per spatial: `voxels[chunk_idx * 64 + mixed_rank * 32 + i]` ONLY for `local_index < MIXED_BLOCKS_PER_CHUNK_BUDGETED = 2` (line 503-509 + helper at `:352-362`). |
| 3 | `compute_voxel_bounds` (`chunk_calc.wgsl:543-600`) | `CHUNKS_PER_SEGMENT * MIXED_BLOCKS_PER_CHUNK_BUDGETED = 8192` workgroups | **Reads voxels[voxel_pair_idx] then writes voxels[voxel_pair_idx] back with AADFs recomputed**. Line 566 + 598. Critical: `voxel_pair_idx = chunk_idx * VOXEL_U32S_PER_CHUNK_BUDGETED + block_in_budget * VOXEL_U32S_PER_BLOCK + local_index/2`. `chunk_idx = params.bounds_chunk_index_offset + chunk_in_seg_idx` where `bounds_chunk_index_offset = slot.0 * 4096` (line 3336 of mod.rs). |
| 4 | `compute_block_bounds` (`chunk_calc.wgsl:608-660`) | `CHUNKS_PER_SEGMENT = 4096` workgroups | Reads blocks_buffer + writes blocks_buffer back with AADFs. |

**Address derivation under streaming:** `chunk_idx = slot * 4096 +
chunk_in_seg_idx`. For slot 88 chunk_in_seg_idx 37: `chunk_idx =
360485`. **Spatial voxel block 0 address = 360485 * 64 + 0 = 23071040**
— exactly the gate's read address. So if slot 88 has ever been
admitted, this chain has written to voxels[23071040..23071040+32].

### 2.2 W2 world-change chain — `naadf_world_change_node`

File: `crates/bevy_naadf/src/render/construction/world_change.rs:362-458`.

Runs in `Core3d::PostProcess` AFTER `naadf_gpu_producer_node`
(`crates/bevy_naadf/src/render/mod.rs:307-310` confirms the order via
`.chain()`). Reads `ConstructionEvents` (drained from main-world
`pending_edits` by `extract_world_changes` at `mod.rs:815-953`).

Per-frame dispatch order (verbatim at `world_change.rs:422-455`,
matches C# `ChangeHandler.cs:203-249`):

1. `apply_chunk_change` (`world_change.wgsl:489-510`) — writes
   `chunks[chunk_idx]` where `chunk_idx = streaming_chunk_index_wc(chunk_pos)`
   from the CPU-emitted packed chunk_pos. **Skips the write on
   EMPTY_SLOT page-fault (line 506).** Does NOT touch voxels.
2. `apply_block_change` (`world_change.wgsl:523-562`) — writes
   `blocks[change_pointer + local_index]` for local_index in [0, 64).
   Address is **verbatim CPU-supplied change_pointer**; no
   `streaming_chunk_index_wc` call.
3. `apply_voxel_change` (`world_change.wgsl:575-627`) — writes
   `voxels[change_pointer + local_index]` for local_index in [0, 32).
   Address is **verbatim CPU-supplied change_pointer**; no
   `streaming_chunk_index_wc` call. **This is the pass that should
   land the brush's voxels at `voxels[23071040..23071040+32]`.**
4. `apply_group_change` (`world_change.wgsl:336-480`) — writes
   `chunks[chunk_idx]` for each chunk in the flood-fill 4³-group.
   Does NOT touch voxels.

**Critical:** `apply_voxel_change` and `apply_block_change` are
PURELY pointer-driven. They write at `change_pointer + i` literally;
the CPU's change_pointer math is the only address-derivation involved
on the GPU side. So **a CPU change_pointer error directly maps to a
wrong-address GPU write**, but there is no second translation layer
on the GPU side that could shift the write.

### 2.3 W3 bounds chain — DISABLED ON STREAMING

File: `crates/bevy_naadf/src/render/construction/mod.rs:3502-3522,
3559-3602`.

The W3 regime-2 background bounds chain is gated on `gpu.bounds_initialized`,
which is only flipped to `true` when the env var
`PHASE_2_11_ENABLE_STREAMING_W3 == "1"` (line 3519). Default streaming
behaviour: bounds chain is dormant — `naadf_bounds_compute_node`
early-returns and never writes to voxels or blocks. Verified at
`mod.rs:3505-3511`.

**So the only voxel-buffer writers active in the post-cold-start
steady state are `apply_voxel_change` (W2) and re-admission of a slot
(which would re-trigger the per-segment producer chain).**

### 2.4 CPU side — `set_voxels_batch` (`world/data.rs:764-1218`)

Verified:

- Streaming branch derives `chunk_idx_spatial` via
  `crate::streaming::chunk_index::streaming_chunk_index(chunk_pos,
  &r.window, size_in_chunks)` at `data.rs:982-996`. Page-faults
  silently drop the edit.
- `voxel_ptr_spatial = chunk_idx_spatial * VOXEL_U32S_PER_CHUNK_BUDGETED
  + block_pos_flat * VOXEL_U32S_PER_BLOCK` (`data.rs:1044-1046`).
- `block_ptr = chunk_idx_spatial * BLOCKS_PER_CHUNK` (`data.rs:1129`).
- Both pointers share the same `chunk_idx_spatial`. **A wrong
  chunk_idx_spatial would shift BOTH block_ptr AND voxel_ptr by the
  same delta.**

### 2.5 Indirection upload — `upload_window_indirection`

File: `crates/bevy_naadf/src/streaming/noise_dispatch.rs:931-949`.

Runs in `Render::Queue` (before the Core3d::PostProcess passes). Writes
`gpu.window_indirection_buffer = streaming_extract.window_indirection`
verbatim (line 948). The source `streaming_extract.window_indirection`
is a clone of the main-world `residency.window.indirection_buffer()`
taken in `extract_streaming_state` at `noise_dispatch.rs:891` — same
ExtractSchedule pass as `extract_world_changes`. So the GPU's
indirection table this frame == the main-world's indirection table at
the start of the render frame.

---

## 3. Hypotheses, ranked by likelihood

### Hypothesis 1 (HIGH confidence) — The impl agent's debug trace is from a different chunk than the gate's decoded centre; the actual centre-chunk voxel record probably IS getting written, but the brush coord falls inside a block that the CPU classifies as MIXED with an outside-sphere corner voxel, and the read at voxel_pair index 0 actually returns the correct 0x80018001 — except a SECOND pass (compute_voxel_bounds, possibly re-firing) is reading the voxels with an incorrect interpretation and rewriting them.

**Evidence FOR:**

- The impl agent's trace shows `voxel_ptr = 119802176` (slot 457 per
  decoded math), but the gate's FAIL decodes slot 88 → voxel_spatial
  23071040. These differ by 96755136 (slot-binding delta of 369).
- The brush is a sphere `radius=6` covering MANY chunks (chunk AABB ~
  3×3×3 = 27 chunks). The impl agent showed ONE trace line; the
  others were not captured. **The trace might be for a peripheral
  chunk, not the centre chunk.**
- The impl agent claims "voxel_ptr matches the assertion's voxel_spatial
  decode exactly" (`05-impl-fix.md` § 4), but `119802176 ≠ 23071040`
  by inspection. **This is a self-diagnosis error.** The agent
  appears to have conflated two different chunks' records OR confused
  the trace's chunk_pos with the gate's chunk_pos.
- The block state DID transition to CHILD at block_spatial 23071040,
  which means the CPU emitted a record with block_ptr = 23071040
  (verified in this dispatch: block_ptr = chunk_idx_spatial * 64
  with chunk_idx_spatial = 360485 ⇒ block_ptr = 23071040). So the
  CPU's `streaming_chunk_index((3253,18,128), ...)` returned 360485
  at brush time — which means the live window indirection at brush
  time had `indirection[pack(local_seg)] = 88` (the same slot the
  gate's post-snapshot decode reads).

**Evidence AGAINST:**

- The impl agent's trace VALUE of `voxel_ptr=119802176` doesn't match
  what `chunk_idx_spatial=360485` would produce. So either the trace
  is for a different chunk, OR the impl agent's debug instrumentation
  was incorrect. Both explanations require dismissing the trace as
  evidence.
- We don't have the actual list of voxel records the CPU emitted, only
  the agent's one-line trace, so we can't rule out the possibility
  that the centre-chunk voxel record was NOT emitted (block was
  classified uniform — but the gate's `post_block_state = 2` (CHILD)
  rules out uniform-full / uniform-empty at block_pos_flat = 0).

**Confidence:** HIGH that the impl agent's diagnosis is unreliable
(internally inconsistent). MEDIUM-HIGH that the centre-chunk voxel
record is emitted and dispatched but the GPU writes empty content +
AADF instead of brush content. The "wrong content" mechanism needs
further investigation.

**Confirms it:** A targeted readback of `voxels[23071040..23071040+32]`
captured RIGHT AFTER `naadf_world_change_node` dispatches (one frame,
same render frame as the brush) — if the voxels contain 0x80018001
patterns there, then a LATER write overwrote them.

**Falsifies it:** A targeted dump of `events.changed_voxels` (the
33-u32-per-record upload buffer) immediately before
`render_queue.write_buffer` at `mod.rs:2203-2210` — if no record
carries `change_pointer = 23071040`, then the CPU never emitted a
record for the centre block.

---

### Hypothesis 2 (HIGH confidence) — The brush's centre block (block_pos_flat = 0 inside chunk (3253,18,128)) is classified UNIFORM_FULL by the CPU, but block_pos_flat = 0 is also being WRITTEN VIA `apply_block_change` AT BLOCK_PTR = 23071040 with content `0x40000001` (UNIFORM_FULL+type 1) — and the gate's logic at `streaming_edit.rs:1213-1214` reads `post_block_state = post_block_word >> 30`, which extracts bits 30-31. **For `0x40000001`, `>> 30 = 1` not 2.** The gate's FAIL claims `post_block_state == 2`. So the centre block is NOT UNIFORM_FULL — but my own analysis below shows ONLY one corner voxel (index 63) is outside the sphere, so the block IS mixed but barely.

**Per-voxel sphere test (verbatim from `editor/tools.rs:318-321`):**
`let d = (voxel.as_vec3() + Vec3::splat(0.5)) - pos; if d.length_squared() < r2 { … }`.

For brush at `pos = (52048, 288, 2048)`, radius = 6 (r² = 36):

- Voxel (3,3,3) inside block (0,0,0) of chunk (3253,18,128) is at
  world voxel (52051, 291, 2051). Centre offset = (3.5, 3.5, 3.5).
  d² = 36.75 > 36. **OUTSIDE — voxel stays empty.**
- All other 63 voxels of this block are inside.

So the block has 63 full voxels and 1 empty voxel → **MIXED**. The CPU
classifier in `set_voxels_batch:1019-1080` correctly marks it
non-uniform; the voxel record is emitted with payload `[pair 0..30 =
0x80018001; pair 31 = 0x00008001]` (where pair 31 carries voxel 62 in
low half = 0x8001 and voxel 63 in high half = 0x0000).

Gate's decode at `streaming_edit.rs:1247-1255` reads
`voxel_pair_u32 = post_voxels[voxel_spatial]` (= post_voxels[23071040]
= pair 0 of block 0 of chunk centre). Expected: `0x80018001`. Reads:
`0x0cc10cc4`. **Not the brush content. Not even close to a partial
brush write — the bytes are computed AADFs.**

**Evidence FOR:**

- Reading shows the block IS mixed. CPU emits voxel record.
- `apply_voxel_change`'s `select(0u, raw_voxel, (raw_voxel >> 15u) !=
  0u)` at `world_change.wgsl:598` preserves full voxels (`0x8001 >>
  15 = 1`). The restoration branch at `:613-616` then restores the
  ORIGINAL value, not the (possibly AADF-augmented) post-bounds
  value.
- So `apply_voxel_change` SHOULD write `voxels[23071040] = (0x8001 &
  0xFFFF) | ((0x8001 & 0xFFFF) << 16) = 0x80018001`.

**Evidence AGAINST:**

- The post-snapshot reads `0x0cc10cc4`, not `0x80018001`. Either
  `apply_voxel_change` didn't write here, OR something OVERWROTE
  after `apply_voxel_change`.
- Given the rest of the analysis points to `apply_voxel_change`
  having run (the block state changed), the OVERWRITE branch is more
  likely.

**Confidence:** HIGH that the centre block is mixed (one corner voxel
outside) and that the CPU emitted a voxel record for it. The MISSING
PIECE is what overwrites `voxels[23071040..23071040+32]` after
`apply_voxel_change`.

**Confirms it:** Add a render-world readback of `voxels[23071040..
23071040+32]` immediately after `apply_voxel_change` (i.e., add a
copy_buffer_to_buffer call right after `dispatch_apply_voxel_change`
in `world_change.rs::naadf_world_change_node`). If the values match
`0x80018001`-style patterns there, `apply_voxel_change` wrote
correctly and a later pass overwrote.

**Falsifies it:** Same readback shows `0x0cc10cc4` — meaning either
the dispatch never wrote there, OR was already overwritten BEFORE
the readback (impossible if readback fires immediately after the
dispatch).

---

### Hypothesis 3 (MEDIUM confidence) — A residency-driver origin shift happens between brush dispatch and post-snapshot, and the slot binding for world_seg (203,1,8) changes; the post-snapshot indirection points to a DIFFERENT slot than the brush wrote to.

**Evidence FOR:**

- The impl agent's trace shows `voxel_ptr = 119802176` ⇒ slot 457
  at brush time.
- The gate's post-snapshot decodes slot 88 ⇒ voxel_spatial = 23071040.
- These differ. A natural explanation is the indirection at pack=280
  changed from slot 457 to slot 88 between brush and post-snapshot.

**Evidence AGAINST:**

- The streaming preset's window covers the FULL world (16×2×16 = 512
  slots; world is 16×2×16 segments). Camera moving by ≤ 1 segment
  wouldn't evict anything (the new window still covers the same
  segments).
- After the +50k pre-warm teleport at Stage D, the gate's `Stage E`
  waits for `STREAMING_EDIT_PRE_WARM_STABLE_TICKS = 4` consecutive
  ticks of `settle_predicate_holds` (`streaming_edit.rs:733-756`).
  During those 4 ticks, no admissions/evictions. After Stage E,
  `PRE_WARM_DONE = true` and `streaming_edit_pre_warm_driver`
  early-returns (`:619-621`).
- `pin_streaming_window_camera` in its post-walk arm (`streaming_window.rs:657-658`)
  is a no-op (doesn't write Transform).
- `track_and_pin_camera` reads no Transform delta (writes
  Transform = `abs_pos.window_local(origin)` each tick; if origin
  doesn't shift, Transform stays the same, abs_pos stays the same).
- So between Stage E and OasisDrainAfter, the camera should be
  stationary → `residency_driver` sees `do_shift = false` → no
  evictions → no rebindings.
- **The impl agent's trace value (`119802176` ⇒ slot 457) cannot be
  reconciled with `block_state changed at block_spatial 23071040`
  (⇒ slot 88) if BOTH come from the same brush call** — because the
  block_ptr and voxel_ptr in `set_voxels_batch` share the same
  `chunk_idx_spatial` (verified at `data.rs:1044-1046, 1129`). So if
  the block state at 23071040 changed, then the CPU emitted block_ptr
  = 23071040, which implies chunk_idx_spatial = 360485 (slot 88) —
  not slot 457.

**Confidence:** MEDIUM that some slot rebinding happens, but LOW
that it explains the observation. The simpler explanation is the
impl agent's trace is from a different chunk.

**Confirms it:** Compare `streaming_extract.window_indirection[280]`
captured during the brush-dispatch frame vs the post-snapshot frame.
If they differ, rebinding occurred.

**Falsifies it:** They match — rebinding is ruled out.

---

### Hypothesis 4 (MEDIUM confidence) — `compute_voxel_bounds` (`chunk_calc.wgsl:543-600`) runs AFTER `apply_voxel_change` (in some flow I haven't traced) and overwrites the brush voxels with AADF-recomputed empty.

**Evidence FOR:**

- The observed voxel content `0x0cc10cc4` matches what `compute_voxel_bounds`
  would produce on empty input. Decoded: `0x0cc4` = 0b0000_1100_1100_0100.
  Bit 15 (state) = 0 (empty). Lower 12 bits = AADF (`0xcc4` = 0b1100_1100_0100
  → 6 × 2-bit fields = `(0b00, 0b01, 0b11, 0b00, 0b11, 0b00)`). Looks
  like a recomputed AADF on input voxel = 0 (empty).
- `compute_voxel_bounds` shader at `:566-598` reads `voxels[voxel_pair_idx]`,
  passes through `compute_bounds_4`, and writes back via `voxels[voxel_pair_idx]
  = lo | (hi << 16u)` on even local_index threads.
- The shader has a "full voxel preserve" branch at `:588-590`:
  `if (state == 1u) { cached_cell[local_index] = orig_voxel; }`. So
  if `apply_voxel_change` had written 0x80018001 first AND
  `compute_voxel_bounds` re-ran after, the state=1 voxels would be
  preserved.
- BUT this preserve branch only fires for `state == 1`. If the
  pre-`apply_voxel_change` voxels were `0x80018001` (state=1) and
  `compute_voxel_bounds` ran AFTER on them, they'd stay full. But the
  observed `0x0cc10cc4` has state=0. So `compute_voxel_bounds` was
  fed EMPTY input — meaning either `apply_voxel_change` never wrote,
  or it wrote then was zeroed by something else, before
  `compute_voxel_bounds`.

**Evidence AGAINST:**

- `compute_voxel_bounds` fires ONLY inside `naadf_gpu_producer_node`
  for new admissions (verified at `mod.rs:3441-3454`). Once cold-start
  completes, no new admissions → no `compute_voxel_bounds` firing.
- The impl-fix log shows `cold_start=true unfulfilled=0` at f=600.
  So no re-admissions expected during the 300-frame post-brush wait.
- The render-graph ordering is `naadf_gpu_producer_node` →
  `naadf_world_change_node` (`render/mod.rs:307-309`). Producer fires
  FIRST in the frame, then world_change. So if both fire in the same
  frame, world_change is LAST → wins (overwrites producer's voxels).
  Hence the producer cannot post-overwrite world_change.

**Confidence:** MEDIUM. The output content matches what
`compute_voxel_bounds` produces on empty input, suggesting the
producer chain DID write empty + AADF at this address — but only if
the producer ran AFTER world_change (or world_change never ran for
this record).

**Confirms it:** Frame-trace timing: check whether
`naadf_gpu_producer_node` re-fires for slot 88 in any frame between
brush-dispatch and post-snapshot.

**Falsifies it:** No re-admission of slot 88 occurs (cold-start
remains stable).

---

### Hypothesis 5 (MEDIUM-HIGH confidence) — The CPU's `streaming_chunk_index((3253,18,128), &window, ...)` returns 360485 correctly at brush time, but the brush's `apply_voxel_change` doesn't actually contain a record with `change_pointer = 23071040` because the per-block uniform-classifier (`set_voxels_batch:1019-1080`) classifies the centre block as UNIFORM_FULL due to floating-point edge cases in the per-voxel distance test, and only `apply_block_change` runs for that block — never `apply_voxel_change`.

**Evidence FOR:**

- Block (0,0,0) of chunk (3253,18,128) has 63 voxels inside the sphere
  and 1 corner voxel (52051, 291, 2051) at distance² = 36.75 > 36
  (just outside).
- However: the centre offset computation uses `(voxel.as_vec3() +
  Vec3::splat(0.5)) - pos`. With pos at exactly (52048.0, 288.0,
  2048.0) (the spawn-pose-derived brush coord) the math should give
  d² = 36.75 exactly. But if pos has a fractional offset (e.g.
  `(52048.0, 288.0, 2048.0)` exactly == `cx + 50000 = 2048.0 + 50000`),
  the f32 arithmetic could produce a slightly different value.

**Evidence AGAINST:**

- The gate's FAIL says `post_block_state == 2` (CHILD), which means
  the block is NOT UNIFORM_FULL post-edit. So the CPU emitted a
  block record with `new_blocks[0] = voxel_ptr | (2<<30)` — meaning
  it WAS classified as mixed.
- If the block was mixed, the voxel record was emitted (per
  `set_voxels_batch:1074-1079`).

**Confidence:** MEDIUM-HIGH that the block IS mixed and the voxel
record IS emitted. LOW that this hypothesis explains the observation.

**Confirms it:** Dump `events.changed_voxels.len()` for the brush
frame — if no record at change_pointer = 23071040 exists, the block
was uniform.

**Falsifies it:** The record exists.

---

### Hypothesis 6 (MEDIUM confidence) — `apply_voxel_change` does run with the correct change_pointer, writes `0x80018001` at voxels[23071040..23071040+32], but a subsequent `compute_voxel_bounds` dispatch — perhaps from re-admission of slot 88 caused by some scenario we haven't traced — overwrites it.

This is a refinement of Hypothesis 4. The mechanism that could
re-admit slot 88 after brush:

- Some implicit eviction (e.g. a slot eviction in service of the
  `clear_on_bind` system, if it runs unexpectedly during the
  post-brush wait).
- A second residency origin shift that subtly evicts slot 88's
  segment and re-admits it.
- Pre-warm Stage E's settle predicate fires repeatedly during the
  300-frame wait if `dispatched_once` ever drops below 512.

**Evidence FOR:**

- The post-edit content (`0x0cc10cc4`) matches `compute_voxel_bounds`
  on empty input.

**Evidence AGAINST:**

- The impl-fix log at f=600 shows `dispatched_once=512`, suggesting
  no re-admission.
- `streaming_edit_pre_warm_driver` is gated on
  `state.phase == E2ePhase::OasisWarmup` (`:627-629`), so it doesn't
  fire post-OasisShootBefore.
- `pin_streaming_window_camera` is a no-op post-walk (`:657-658`).

**Confidence:** MEDIUM. Requires a hidden mechanism that re-admits
slot 88, which I haven't identified in the code paths I traced.

**Confirms it:** Trace residency.admissions_this_frame across all
frames between brush and post-snapshot.

**Falsifies it:** No admissions fire.

---

### Hypothesis 7 (LOW-MEDIUM confidence) — The `apply_group_change` flood-fill `compute_change_groups` (`change_handler.rs:127-292`) re-derives chunk-layer AADFs over a large radius around the brush; the resulting `apply_group_change` shader dispatch at `world_change.wgsl:336-480` writes chunks_buffer (NOT voxels). But the W2 chain's interaction with subsequent renderer reads from chunks_buffer → blocks → voxels might cause stale slot lookups.

**Evidence FOR:**

- `compute_change_groups` does a 27-cell BFS + 7-round AADF propagation
  around the edited chunks (`change_handler.rs:159-269`). Under the
  streaming preset's size 256³ in groups it could cover many segments.
- `apply_group_change` runs the GPU dispatch and writes chunks_buffer.

**Evidence AGAINST:**

- `apply_group_change` does NOT touch voxels. So even if it runs
  aggressively, voxels[23071040] is untouched.
- The reader doesn't loop back to the producer chain just because
  chunks_buffer changes.

**Confidence:** LOW-MEDIUM. Most likely irrelevant to the voxel-content
question, but worth noting because the impl agent's § 8.7 specifically
flagged this.

**Confirms it:** Inspect post_chunks snapshot for unexpected state
changes at chunks far from the brush.

**Falsifies it:** Only the brush's neighbouring chunks' chunks_buffer
state changed; the voxels buffer is unaffected.

---

### Hypothesis 8 (LOW confidence) — The pack_chunk_pos truncation bug bites.

`pack_chunk_pos(p)` at `aadf/edit.rs:203-205` is
`p[0] | (p[1] << 11) | (p[2] << 21)`. Chunk x = 3253 has bit 11 set
(3253 = 0xCB5; 11-bit mask 0x7FF allows up to 2047). `3253 & 0x7FF =
1205`. So the packed value is `1205 | (18 << 11) | (128 << 21)`. When
the GPU unpacks at `world_change.wgsl:497-501`:
```wgsl
let chunk_pos = vec3<u32>(
    change.x & 0x7FFu,        // = 1205
    (change.x >> 11u) & 0x3FFu, // = 18
    change.x >> 21u,            // = 128
);
```
The GPU sees chunk_pos = (1205, 18, 128), NOT (3253, 18, 128).
`apply_chunk_change` then calls
`streaming_chunk_index_wc((1205, 18, 128))` → `seg_local = (75, 1, 8)`
→ `pack = 75 + 16 + 256 = 347` → reads `indirection[347]` (some other
slot) → writes `chunks[wrong_chunk_idx]`.

**Evidence FOR:**

- The truncation is real and verifiable. `3253 > 2047` triggers it.
- `apply_chunk_change` is the only W2 shader that calls
  `streaming_chunk_index_wc` on a packed-and-unpacked chunk_pos. The
  other three (`apply_block_change`, `apply_voxel_change`) use raw
  `change_pointer`.

**Evidence AGAINST:**

- `apply_chunk_change` only writes the chunks_buffer, NOT voxels.
  So this bug doesn't directly explain the voxel-content failure.
- The CPU emits both the packed chunk_pos (for `apply_chunk_change`)
  AND the raw spatial change_pointers (for `apply_block_change` and
  `apply_voxel_change`). The block_ptr = chunk_idx_spatial * 64 is
  raw; not truncated. So the block write lands correctly.
- The gate's `post_block_state` change verifies `apply_block_change`
  wrote the right state. So at least the block-record path is
  unaffected by the truncation.
- But the truncation DOES corrupt `apply_chunk_change`'s
  chunks_buffer write — the renderer would later read
  `chunks[wrong_chunk_idx]` for the brush's chunk position via
  `streaming_chunk_load` (assuming the renderer's chunk_pos is in
  window-local coords, which differ from the world chunk_pos the
  brush emits). **This is a real bug but tangential to the voxel-
  content question.**

**Confidence:** LOW that this explains the voxel-content failure;
HIGH that this is a real second-order bug for `apply_chunk_change`
on streaming presets where world chunk x ≥ 2048 (which the streaming
world ALWAYS is — `WORLD_SIZE_IN_CHUNKS.x = 256`, but world x ranges
[0, 4096) ⇒ chunk x ranges [0, 256), so this doesn't actually trigger
on the streaming world's chunk extent. **But the BRUSH coord under
the +50k pre-warm puts the brush at world chunk x = 3253, which DOES
trigger.** So the brush at world chunk x ≥ 2048 hits this truncation.

**Confirms it:** Inspect post_chunks snapshot at a wrong chunk_idx
(slot indirection[347] * 4096 + chunk_in_seg_idx for the brush's
chunk_in_seg = (5, 2, 0) ⇒ chunk_in_seg_idx = 37). If a stale write
exists there with the brush's chunk_state value, the truncation
fired.

**Falsifies it:** post_chunks[correct_chunk_idx] carries the brush's
state value, and post_chunks[wrong_chunk_idx] is unchanged.

**FLAG TO ORCHESTRATOR — POTENTIALLY FOUNDATIONAL:** The
`pack_chunk_pos` bit-layout `p[0] | (p[1]<<11) | (p[2]<<21)` was
designed for a fixed-world chunk extent <= (2048, 1024, 2048) and
DOES NOT WORK for the streaming preset's effectively-infinite world
where chunk x can be ≥ 2048 (e.g. brush at world x = 52048 hits chunk
x = 3253). This is a **separate, real bug** that the impl-fix's
design did not address. It currently only manifests in
`apply_chunk_change`'s chunks_buffer write, but it also affects the
flood-fill `compute_change_groups` (`change_handler.rs:127-292`):
that loop uses `pack_chunk_pos(group_pos)` at line 151 where
group_pos < `size_in_groups = size_in_chunks / 4 = (64, 8, 64)` —
so for streaming brush at world chunk x = 3253, group x = 813. That
also exceeds 2047 / 4 = 511 if the brush is far enough out, but here
813 < 2048 (the 11-bit limit) so it fits. Marginal — depends on the
specific brush position.

---

### Hypothesis 9 (LOW confidence) — A CPU-mirror layout bug: the `voxels_cpu.resize(needed, 0)` at `data.rs:1054-1057` grows the Vec to cover the brush's spatial offset, but the GPU's `voxels` buffer is sized to `chunk_count * 64 * 4 bytes` per `prepare.rs:382-396`. If the CPU mirror's spatial offset exceeds the GPU buffer's capacity, the change_pointer the CPU emits would be > `voxels_buffer.size() / 4`, causing the GPU `apply_voxel_change` to write out-of-bounds (silently — wgpu doesn't panic on storage-buffer OOB writes, they just no-op).

**Evidence FOR:**

- chunk_count = 2_097_152 (streaming preset). voxels buffer size =
  2_097_152 * 64 = 134_217_728 u32s.
- voxel_spatial = 23071040 ≪ 134_217_728. **In bounds.**

**Evidence AGAINST:**

- 23071040 is well within bounds. OOB not the cause.

**Confidence:** LOW. Falsified by inspection.

---

### Hypothesis 10 (LOW confidence) — The shader's `select(0u, raw_voxel, (raw_voxel >> 15u) != 0u)` empty-voxel-reset at `world_change.wgsl:598` zeroes the brush voxel.

For brush voxel pair `0x80018001`, `raw_voxel = 0x8001` for even
thread, `0x8001` for odd. `raw_voxel >> 15 = 1`. So `cur_voxel =
raw_voxel`, not zero. Then the restoration branch at `:613-616`
restores `cur_voxel = 0x8001`. Then the write packs `lo | (hi << 16)
= 0x80018001`. **Correct write — no zeroing.**

**Confidence:** LOW. The reset only applies to empty voxels; full
voxels pass through and get restored.

---

## 4. Cross-check against the architect's assumptions (§ 11 of `03-design.md`)

| # | Assumption | Verdict |
|---|---|---|
| 1 | `Res<Residency>` accessible from `editor::apply_edit_tool` and brush systems | **Verified** by impl-fix (brush takes `Option<&Residency>`; e2e gate passes it through). |
| 2 | `WindowedSlotMap` is `Clone` | **Not exercised** — the impl-fix took the closure-via-reference path that doesn't need Clone. |
| 3 | `Residency::window` is `pub` | **Verified** (`residency.rs:99`). |
| 4 | GPU buffer sizes accommodate the spatial-address range | **Verified** by inspection — 134 MiB voxels buffer >> 23071040. |
| 5 | `populate_cpu_mirror_from_gpu_producer` doesn't run on streaming | **Verified** — `model_data.is_none()` short-circuits. |
| 6 | Streaming world has chunk_x ∈ [0, 256) for the CPU mirror's chunk extent | **VIOLATED.** The brush coord under the +50k pre-warm puts world chunk x = 3253. The `pack_chunk_pos` 11-bit field for X (`aadf/edit.rs:203`) silently truncates anything ≥ 2048. **This is the architect-unflagged constraint that the streaming-edit pre-warm gate's choice of brush coord (`+50_000 voxels along +X`) inadvertently violates.** See Hypothesis 8 above. |
| 7 | Brush coord (52048, 288, 2048) is in resident segment | **Verified** — `pack(8,1,8) = 280` and `indirection[280] = 88` per gate decode. |
| 8 | `apply_block_edit_cpu` / `apply_voxel_edit_cpu` are address-agnostic | **Verified** at `edit.rs:91-177`. |
| 9 | 32× over-budget margin for `MIXED_BLOCKS_PER_CHUNK_BUDGETED = 2` | **Potentially violated for brush radius 6.** The brush sphere with radius 6 covers ~27 chunks fully + partial. For the centre chunk, blocks (0,0,0), (1,0,0), (0,1,0), (1,1,0), (0,0,1), (1,0,1), (0,1,1), (1,1,1) — 8 blocks — are touched. But only 2 mixed-block slots per chunk are reserved! Blocks beyond budget are DEGRADED to UNIFORM_EMPTY at chunk_calc time (`chunk_calc.wgsl:447-453`). **The brush write at block_pos_flat = 0 is within budget (block_pos_flat = 0 < 2) ✓ — but blocks 2..7 of the centre chunk are NOT in voxel budget; if their content is mixed, they'd be degraded.** The block_change record emits 64 block words; block_pos_flat ≥ 2 still gets BLOCK_STATE_CHILD | voxel_ptr in the CPU emission, but the renderer's ray_tracing.wgsl path filters out CHILD blocks at block_pos_flat ≥ 2 (per `ray_tracing.wgsl:351-356` comment). **Tangential to the centre-block question but worth flagging.** |
| 10 | `Residency` not available in post-App | **Verified** — the gate uses snapshots. |

**Assumption #6 is INVALIDATED by the post-fix state.** The architect's
design didn't enumerate this constraint and didn't gate the brush
coord on `chunk_x < 2048`. The +50k pre-warm at `streaming_edit.rs:79`
chose `STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS = 50_000` to mirror
`farlands-walkback`, but `farlands-walkback`'s pre-warm cycle teleports
THERE then back to spawn — its captures are at the SPAWN pose, not at
+50k. The streaming-edit gate's redirect KEEPS the camera at +50k for
the brush — putting brush coord at world chunk x = 3253, which
**violates the 11-bit pack_chunk_pos constraint for the chunks_buffer
write path** (Hypothesis 8). This is a NEW finding from this dispatch.

**Assumption #9 (mixed-block budget) is a constraint the brush radius
6 inadvertently approaches** — but block_pos_flat = 0 (the gate's
decode point) is always within budget, so the constraint violation
doesn't directly explain the voxel-content failure. Flag for orchestrator.

---

## 5. Recommended next diagnostic probe (NOT a fix)

The orchestrator should dispatch a focused read-only probe agent (with
permission to add temporary instrumentation and re-run the gate) to
**discriminate between Hypothesis 1/2 (voxel record correctly emitted
but somehow overwritten) and Hypothesis 5/6 (voxel record never made
it to the GPU buffer at the right address).**

### Recommended probe shape

1. **Dump the full `events.changed_voxels` Vec** immediately before
   the `render_queue.write_buffer` call at
   `crates/bevy_naadf/src/render/construction/mod.rs:2203-2210`. Walk
   the Vec in 33-u32 records; for each record, decode the
   `change_pointer` (first u32) and check if any record carries
   `change_pointer == 23071040`. If yes — record exists. If no — the
   CPU never emitted it (Hypothesis 5 confirmed).
2. **Dump the full `events.changed_blocks` Vec** similarly. Verify a
   record with `change_pointer = 23071040` (= block_ptr) exists,
   and inspect the 64 block words to confirm `new_blocks[0]` has
   `state == 2` (CHILD; not 1 = UNIFORM_FULL).
3. **Add an immediate-post-`apply_voxel_change` readback**: copy
   `world_gpu.voxels.buffer()[23071040..23071040+32]` to a staging
   buffer in `naadf_world_change_node` (in `world_change.rs` after
   `dispatch_apply_voxel_change`), poll, dump. Compare against the
   CPU-side `payload[]` the brush emitted.
4. **Inspect `streaming_extract.window_indirection[280]` across
   frames** between brush dispatch and post-snapshot. If it changes,
   slot rebinding (Hypothesis 3) occurred.
5. **Log `residency.admissions_this_frame` and `residency.evictions_this_frame`**
   each frame between brush and post-snapshot. If any admissions/
   evictions fire, the per-segment producer chain re-ran (Hypothesis 6).
6. **As a separate probe**: dump `post_chunks` at the wrong-pack
   chunk_idx (slot at `indirection[347] * 4096 + 37`) to verify the
   `pack_chunk_pos` truncation bug (Hypothesis 8). Expected: that
   chunk has the brush's `new_chunk_value` written to its chunks_buffer
   entry. The correct chunk (`indirection[280] * 4096 + 37`) should
   either be UNCHANGED (truncation bug) or have a correct write
   (no bug).

The probe is read-only-with-instrumentation, NOT a fix. After the
probe completes, the orchestrator will have the data to decide
whether the next dispatch is:

- A scope-correction (move the brush coord to chunk_x < 2048,
  e.g. teleport pre-warm to +Z instead of +X), OR
- A fix to `pack_chunk_pos`'s bit layout, OR
- A fix to whatever the actual GPU-side dispatch / read mechanism is,
  OR
- A different approach entirely.

---

## 6. Side notes / observations / complaints

### 6.1 The impl agent's self-diagnosis contains an arithmetic inconsistency

`05-impl-fix.md` § 4 claims "The voxel_ptr (`119802176`) matches the
assertion's voxel_spatial decode exactly." But the assertion's FAIL
message names `voxel_spatial = 23071040`, not 119802176. These
differ by 96755136 (which corresponds to ~369 slots worth of
chunk_idx_spatial). The impl agent's self-diagnosis treats them as
equal, which is factually wrong. **This is the "adaptive thinking
failure mode" the vigilance preamble warned about — the agent
asserted equality without arithmetic verification.**

The diagnostic implication: **the impl agent's claim that "the CPU
emits the right payload at the right address" is unverified**. They
may have inserted the debug `eprintln!` at a code path that's not
the one the production brush uses (e.g. `process_edit_batch` instead
of `set_voxels_batch`), or they may have logged a different chunk's
record (the sphere brush emits records for ~27 chunks). The trace
output is not load-bearing evidence for "the CPU is correct".

### 6.2 The +50k pre-warm violates the `pack_chunk_pos` 11-bit X constraint

The streaming preset's WORLD_SIZE_IN_CHUNKS = (256, 32, 256), so
non-edited-from-far-positions normal chunk x ∈ [0, 256). All fits in
the pack_chunk_pos 11-bit X field.

**But the gate's +50k pre-warm teleports the camera to world x =
52048**, putting the brush coord at world chunk x = 3253 — which
overflows the 11-bit field (max 2047). The packed chunk_pos is
silently truncated to x' = 1205 (3253 % 2048).

This is a **separate, real bug** that:
- Doesn't manifest in production gameplay (camera typically near
  spawn, chunk x < 2048).
- DOES manifest in the streaming-edit gate (chose +50k pre-warm).
- Affects `apply_chunk_change` and `apply_group_change` (both unpack
  chunk_pos and use it for chunks_buffer indexing).
- Does NOT affect `apply_block_change` or `apply_voxel_change` (these
  use raw spatial change_pointers, not packed chunk_pos).

**The orchestrator should consider whether to (a) widen pack_chunk_pos
to 12-bit X, (b) change the gate's pre-warm direction or magnitude
to keep chunk x < 2048, or (c) both.** The brief asked diagnose-first
not to widen scope, but **this is a foundational bug** that the
deeper-scope fix's architecture didn't anticipate.

The `farlands-walkback` gate also teleports to +50k but RETURNS the
camera to spawn before its captures — so it never triggers this bug.
The streaming-edit gate's redirect breaks symmetry with farlands-walkback
by KEEPING the camera at +50k.

### 6.3 The user-decision to drop dedup on streaming is internally consistent

The impl-fix correctly drops the `BlockHashingHandler` dedup on
streaming (per design § 2.3). On streaming, each chunk's voxel slot
is per-chunk-spatial; dedup is structurally impossible. The non-
streaming path retains dedup for C# faithfulness. This part of the
design is solid.

### 6.4 The deeper-scope (CPU mirror layout) decision was correct

The verification's § 4 demonstration that under streaming the CPU
mirror is installed empty and stays empty — making `ray_traversal`
silently broken — is borne out by the impl-fix's experience.
`set_voxels_batch`'s defensive bounds checks (`05-impl-fix.md` § 8.1
items) were needed precisely because of this. Don't second-guess this
decision.

### 6.5 The `compute_voxel_bounds` is suspicious as a "writes empty + AADF"
candidate, but the timing doesn't support it

`0x0cc10cc4` decodes as empty voxels with AADF. `compute_voxel_bounds`
produces this exact pattern. But it only fires inside
`naadf_gpu_producer_node` for new admissions, and per the impl-fix
log no new admissions fire post-cold-start. **Unless there's a hidden
re-admission mechanism, this hypothesis fails to explain the
observation.** The orchestrator's next probe should specifically
look for unexpected admissions.

### 6.6 The W3 bounds chain is disabled on streaming — not a candidate

`PHASE_2_11_ENABLE_STREAMING_W3` env var default is unset; chain
stays disabled. Rules out W3 as the overwriter.

### 6.7 SUSPICION: this orchestration may be heading in the wrong direction

The deeper-scope decision (CPU mirror + change-pointer math) was
correct in scope but **may have underestimated the depth**. The
streaming preset's coordinate-system has multiple invariants the
deeper-scope fix did not enumerate:

1. The 11-bit pack_chunk_pos X field (broken at world chunk x ≥
   2048 — Hypothesis 8 / § 6.2).
2. The MIXED_BLOCKS_PER_CHUNK_BUDGETED = 2 cap (only block_pos_flat
   < 2 can hold voxel content; blocks ≥ 2 are degraded).
3. The per-segment producer chain reading voxels and overwriting
   with AADFs (compute_voxel_bounds re-run scenario).
4. The window_indirection's per-frame extract/upload (small race
   window between brush dispatch and GPU write — though I traced
   no race here, it's a potential concern).

**The next dispatch should be the probe to discriminate hypotheses,
NOT another fix attempt.** The orchestrator should also consider
whether the gate's choice of brush coord at world chunk x = 3253
is the actual smell — pre-warm direction is a gate-mechanism
detail, not a deep design choice. Moving the pre-warm to +Z (so
chunk x stays small) would sidestep Hypothesis 8 without changing
anything else.

### 6.8 SUSPICION: the gate's content-decode might itself be wrong

The gate decodes `local_seg = world_seg - post_warm_origin`. If
`post_warm_origin` was captured WRONG (e.g. captured before residency
shifted), the decoded slot would be wrong. Verified the capture
sequence at `streaming_edit.rs:733-755` — Stage E captures
`residency.origin()` AFTER settle predicate held for 4 ticks.
Should be correct.

But the gate's decode does NOT account for the case where the
post-snapshot indirection was taken at a different origin than the
brush dispatch. If origin shifted between Stage E and brush time
(impossible per my analysis, but worth verifying empirically), the
gate's `local_seg = world_seg - post_warm_origin` would be wrong.

### 6.9 Stink: the gate's brush coord is dependent on `farlands-walkback`'s pre-warm value

The streaming-edit gate's `STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS = 50_000`
is hardcoded to mirror `farlands-walkback::PRE_WARM_OFFSET_VOXELS`.
But the two gates have DIFFERENT requirements:

- `farlands-walkback`: teleport to +50k, settle, teleport back, capture
  at spawn. The +50k is just for cold-start regime priming.
- `streaming-edit`: teleport to +50k, capture AT +50k. The brush is
  AT +50k.

The user-confirmed need was "move camera 50k forward before
screenshotting and doing edits" (impl-gate round 3 redirect § 1).
But "50k forward" was inherited literally from `farlands-walkback`
without checking whether the chunk_pos thus implied is reachable
through the pack_chunk_pos bit layout.

**This is a stink mark: the orchestration accepted "+50k" as a
parameter without validating its constraints.**

### 6.10 The faithful-port rule is preserved

The R26 spatial-address scheme remains; the impl-fix preserves all
sanctioned C# behaviours; no Bevy-only divergences introduced beyond
what the R26 design approved. The remaining bug is in NEW Bevy code
(the +50k pre-warm and the gate's brush coord choice), not in the
C#-faithful path.

### 6.11 Subjective — the diagnose-first dispatch was the right call

The orchestrator's decision to dispatch a read-only diagnostic
instead of letting the impl agent continue iterating was correct.
The impl agent's self-diagnosis contained at least one verifiable
error (§ 6.1). Without this dispatch, the next fix attempt would
have been against the agent's incorrect mental model.

The recommended probe (§ 5) is the minimum-information-gain
intervention — it discriminates between the top 2-3 hypotheses
without proposing a fix.

### 6.12 The vigilance preamble paid off again

I was about to credit the impl agent's "voxel_ptr=119802176 matches
voxel_spatial decode" claim, but checking the arithmetic showed
`119802176 ≠ 23071040`. The impl agent's confident-sounding
self-diagnosis was internally inconsistent. **Verify every numeric
claim with arithmetic before treating it as evidence.**

---

End of diagnosis. Status: enumerated 10 hypotheses, ranked by
likelihood, cross-checked the architect's assumptions, surfaced a
NEW foundational concern (pack_chunk_pos 11-bit X truncation under
+50k pre-warm) that the architect's design did NOT enumerate, and
recommended a focused read-only probe.

The orchestrator should NOT dispatch another fix attempt. The next
dispatch should be the probe in § 5 (with instrumentation permissions).
After the probe completes, the orchestrator will have data to either:

(a) Identify the actual overwriter (Hypothesis 1/2/4/6), OR
(b) Confirm the brush coord is the foundational problem (Hypothesis
    8 / § 6.2), in which case the fix is gate-side (move the pre-warm
    to +Z, or pack_chunk_pos's bit layout — orchestrator picks).

Either way, no speculative fix should be attempted before the probe
returns concrete evidence.
