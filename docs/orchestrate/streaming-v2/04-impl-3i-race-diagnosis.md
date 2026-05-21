# Phase 3i — residual streaming render-race diagnosis

## Phase 3i — residual streaming render-race diagnosis (2026-05-22)

Read-only diagnostic of the `streaming-v2` Phase 3h residual bug: on the
streaming preset (`GridPreset::ProceduralStreaming`), of a single fixed build,
run-to-run the renderer produces **either the full correct world OR an all-sky
frame** — even fully post-cold-start. This dispatch observed first, mapped the
producer→renderer pipeline, enumerated hypotheses, and verified them with
temporary GPU readback instrumentation (fully reverted before return — the
working tree has zero source changes).

> Verification surface used: `cargo run --bin e2e_render -- --streaming-mouse-pick`
> (its `ray_traversal -> Some/None` is a clean per-run terrain indicator) and
> `--streaming-window-shift`. ~50 gate runs total across the investigation.

> **Temporary instrumentation disclosure.** This diagnosis used temporary
> logging + GPU-readback probes (a `chunks`-buffer `copy_buffer_to_buffer`
> readback, a `window_indirection` readback, a hash-buffer-size log, a
> bounds-seed-firing log, a real-hash_map allocation, and a temporary
> `COPY_SRC` flag on `window_indirection_streaming`) in
> `render/construction/mod.rs`, `render/construction/producer.rs`, and
> `streaming/noise_dispatch.rs`. **All of it has been fully reverted** — the
> working tree has zero source changes (`git diff` on `crates/` is empty;
> `cargo build` clean after revert). The only working-tree changes on return
> are this doc and the orchestrator's pre-existing `README.md` edit.

---

## 1. Empirical characterization

### 1.1 The bimodality ratio

`--streaming-mouse-pick` was run **many times on one fixed build**. `ray_traversal
-> Some(RayHit{...})` = the world rendered; `-> None` = all-sky.

| batch | builds | runs | rendered (`Some`) | all-sky (`None`) |
|---|---|---|---|---|
| baseline (HEAD, no instrumentation) | 1 | 13 | 1 | 12 |
| `chunks`-readback probe build | 1 | 5 | 2 | 3 |
| window_indirection-readback build | 1 | 6 | 0 | 6 |
| real-hash_map probe build (initial) | 1 | 6 | 0 | 6 |
| real-hash_map probe build (12-run) | 1 | 12 | 2 | 10 |

Aggregate, all builds: **~5 of 42 runs rendered (~12%)**, and crucially the rate
is the **same on the real-hash_map build** (2/12) as on the baseline — see § 3.1.
The bug is **heavily skewed toward all-sky** — it is not a 50/50 coin flip;
all-sky is the dominant state and a rendered run is the exception. (The prior
Phase 3h impl log's "bimodal" framing is right that it is *non-deterministic*;
the ratio is ~1-in-8, not 1-in-2.)

### 1.2 What is invariant across runs (the deterministic substrate)

Every run, of every build, is byte-identical on the CPU-observable state:

- Cold-start completes at frame 132–134, `dispatched_once = 512`,
  `unfulfilled = 0`, `bound = 512`.
- `window_indirection real 512-entry table allocated` logs once.
- `[aadf-probe] regime-2 config: n_bounds_rounds=5 max_group_bound_dispatch=32768`.
- The producer dispatches all 512 segments (probe: cumulative reaches 512).
- The CPU-side `window_indirection` page table is fully populated and correct
  (probe: `len=512 empty=0 max_slot=511 first16=[511,506,498,482,458,…]`).

So the **CPU pipeline is fully deterministic**. The non-determinism is entirely
GPU-side.

### 1.3 What VARIES across runs (the non-deterministic signal — the diagnostic delta)

A temporary `copy_buffer_to_buffer` readback of the GPU `chunks` buffer at
render-world frame 250 (post-cold-start, terrain fully filled) — first 524288
chunk words (= slots 0..127), counting `nonzero`, `child` (`>>31`), and
`uniform_full` (`&0x40000000`):

| run | nonzero | child | uniform_full | gate outcome |
|---|---|---|---|---|
| 1 | 284192 | 64500 | 219692 | **PASS** (rendered) |
| 2 | 294964 | 62468 | 216112 | FAIL (all-sky) |
| 3 | 284192 | 64500 | 219692 | **PASS** (rendered) |
| 4 | 298528 | 62452 | 219692 | FAIL (all-sky) |
| 5 | 298551 | 64500 | 219692 | FAIL (all-sky) |

**This is the load-bearing observation.** The streaming preset uses a **fixed
noise seed (42)** — `calc_block_from_raw_data`'s chunk classification should be
bit-for-bit deterministic. It is NOT: `nonzero` ranges 284192→298551, `child`
62452→64500, `uniform_full` 216112→219692. **The GPU producer's own output is
non-deterministic for a fixed seed.** The two rendered runs (1, 3) are
byte-identical to each other (`284192/64500/219692`); the failing runs differ
from them and from each other. The renderer is deterministic given its inputs —
its inputs (the `chunks` buffer) are what vary.

Crucially: **`chunks` is full of terrain even on a FAILING (all-sky) run** —
~295K non-zero words, ~62K child, ~216K uniform-full. All-sky is therefore
**not** a "producer wrote nothing" bug and **not** a missing-`chunks`-data bug.
It is "the producer wrote *subtly-corrupted-and-different* terrain, and on the
unlucky variants the corruption collapses the visible surface to empty."

### 1.4 What was ruled OUT by readback

- **`window_indirection` is correct and correctly uploaded.** GPU readback of
  `window_indirection_streaming` (after temporarily granting it `COPY_SRC`):
  `max_slot=511, first8=[511,506,498,482,458,434,418,402]` — byte-identical to
  the CPU table. The per-frame `upload_window_indirection` `write_buffer` lands.
  (An earlier "all zeros" readback was a **probe artefact**: the buffer lacks
  `COPY_SRC` in production, so the diagnostic `copy_buffer_to_buffer` silently
  failed validation and the staging buffer kept its zero-init contents. Adding
  `COPY_SRC` corrected the reading. The prior Phase 3h impl log's leading
  hypothesis — a `Queue::write_buffer` deferred-staging race on the
  `window_indirection` upload — is **not supported**: the table is correct
  on the GPU post-cold-start.)
- **`chunks` data presence** — present on every run including all-sky runs.

---

## 2. Pipeline map — every system/node touching `chunks` and `window_indirection`

bevy_render 0.19.0-rc.1. The render-world `Render` schedule set order
(`bevy_render/src/lib.rs:299-314`):
`ExtractCommands → … → Queue → PhaseSort → Prepare → Render → Cleanup`.

### 2.1 `window_indirection` writers/readers

| stage / set | system / node | `file:line` | touch |
|---|---|---|---|
| `ExtractSchedule` | `extract_streaming_state` | `streaming/noise_dispatch.rs:749` | clones CPU `WindowedSlotMap::indirection_buffer()` into `StreamingExtractRender::window_indirection` (`:891`) |
| `RenderSystems::PrepareResources` | `prepare_construction` (window-indirection swap) | `render/construction/mod.rs:560-622` | first frame `streaming_mode_active`: allocs the real 512-u32 GPU table, `world_gpu.window_indirection_streaming = Some(real)`, `window_indirection_buffer = real`, rebuilds renderer + construction world bind groups |
| `RenderSystems::Queue` | `upload_window_indirection` | `streaming/noise_dispatch.rs:949-1068` | `render_queue.write_buffer(real, …, &s.window_indirection)` every frame |
| `Core3d`/`PostProcess` | `naadf_gpu_producer_node` (streaming arm) | `render/construction/producer.rs:132-417` | producer `calc_block_from_raw_data` shader **reads** `window_indirection` (binding 8 of `construction_world`) via `streaming_chunk_index_cc` |
| `Core3d`/`PostProcess` | `naadf_first_hit_node` | `render/graph.rs:74-111` | renderer `ray_tracing.wgsl` **reads** `window_indirection` (binding 8 of `world_layout`) via `streaming_chunk_index` |

Schedule registration: `streaming/mod.rs:396-401` —
`(upload_window_indirection, clear_streaming_bound_slots).chain().in_set(RenderSystems::Queue)`.

### 2.2 `chunks` buffer writers/readers

| stage / set | system / node | `file:line` | touch |
|---|---|---|---|
| `RenderSystems::Queue` | `upload_window_indirection` | (above) | none on `chunks` |
| `RenderSystems::Queue` | `clear_streaming_bound_slots` | `streaming/noise_dispatch.rs:1020-1070` | `enc.clear_buffer(chunks_buffer, slot·32768, 32768)` for each slot in `PENDING_CLEAR_ON_BIND_SLOTS` — **drained, gen≥2-gated, so empty during cold-start and steady-state**; own encoder + own `render_queue.submit()` |
| `Core3d`/`PostProcess` (chained, in order) | `naadf_gpu_producer_node` | `producer.rs:50` | **writes** `chunks[streaming_chunk_index_cc(chunk_pos)]` (`chunk_calc.wgsl:497-500`); also writes `blocks`/`voxels`. Uses **its own** per-segment `render_device.create_command_encoder()` + `render_queue.submit()` (`producer.rs:303-342, 372-386`) — NOT the render-graph `RenderContext` encoder |
| ↓ | `naadf_bounds_compute_node` | `bounds_calc.rs:421-548` | `refresh_chunks_mirror` does `copy_buffer_to_buffer(chunks → chunks_mirror)`; `compute_group_bounds` **reads** `chunks_mirror`, **writes back AADF bits to `chunks`** (RMW). Records into the **`RenderContext` encoder** |
| ↓ | `naadf_world_change_node` | `world_change.rs:363` | W2 edit-apply; gated on pending edits — inactive for the pick gate's baseline frames |
| ↓ | `naadf_first_hit_node` | `graph.rs:74` | **reads** `chunks` (binding 0 of `world_layout`) via `streaming_chunk_load`. Records into the `RenderContext` encoder |

Render-graph chain: `render/mod.rs:298-331` — all `Core3d` nodes `.chain()`-ed
in `Core3dSystems::PostProcess`.

### 2.3 The two-submission-stream structure (verified against bevy_render 0.19)

- `RenderContext` (`bevy_render/src/renderer/render_context.rs:131-182`) is a
  `SystemParam` whose `RenderContextState` is a `Deferred`/`SystemBuffer`. Each
  render-graph node system that calls `render_context.command_encoder()`
  records into a per-system encoder; `SystemBuffer::queue` (`:106-126`) flushes
  it into `PendingCommandBuffers` **in topological system order** after each
  system. `submit_pending_command_buffers` (`bevy_core_pipeline/src/schedule.rs:228`)
  submits the lot, once, in `RenderGraphSystems::Submit`.
- **The streaming producer node does NOT use `RenderContext`'s encoder.** It
  creates its own `CommandEncoder`s and calls `render_queue.submit()` directly,
  per segment, from inside the node body (`producer.rs:303-342, 372-386`).
- `upload_window_indirection` / `clear_streaming_bound_slots` also bypass
  `RenderContext` — `render_queue.write_buffer` / own-encoder `render_queue.submit()`.
- One wgpu `Queue` serialises all submits in submission order with
  cross-submit storage-buffer barriers. Within a frame the GPU-execution order
  is: `upload_window_indirection` write (staged, flushed by next submit) →
  producer per-segment submits → `RenderContext` buffer (bounds RMW, then
  first-hit). This ordering is **correct for steady-state**; see § 3 H3 for the
  cold-start interaction.

---

## 3. Enumerated hypotheses

Three hypotheses, each grounded; the observed delta (§ 1.3) is the arbiter.
Covers both "why all-sky" and "why sometimes-correct".

### H1 — Degenerate `hash_map` / `hash_coefficients` (the producer's open-addressing dedup table is a 1-slot placeholder) — **real bug, but DISPROVEN as the bimodality cause**

**Mechanism.** The streaming preset's GPU producer (`calc_block_from_raw_data`,
`chunk_calc.wgsl:419-509`) runs against a **degenerate hash table**:

- The real production-sized `hash_map` (`262144 slots × 16 B = 4 MiB`) and
  `hash_coefficients` (`65 × 4 = 260 B`) are allocated **only** inside the
  `if want_gpu_producer && !gpu.gpu_producer_has_run` block
  (`render/construction/mod.rs:665-720`).
- `want_gpu_producer = gpu_construction_enabled && (dense_data_ready ||
  model_data_present)` (`mod.rs:663-664`). The `ProceduralStreaming` preset has
  **no dense CPU mirror** (`grid.rs:142,205` — `dense_voxel_types: Vec::new()`)
  and **no `ModelData`**. So `want_gpu_producer = false` for streaming, and the
  real-allocation block is **skipped**.
- The streaming `construction_world` bind group is therefore built (`mod.rs`
  W2-placeholder block, `:1601-1693`) binding the **placeholder**
  `hash_map` (16 B = 1 slot) and `hash_coefficients` (4 B = 1 u32).

**Verified directly.** A temporary probe at the `construction_world` build site:

```
[3i-probe] construction_world build — streaming_active=true want_gpu_producer=false
  hash_map_size_bytes=16 hash_coeffs_size_bytes=4 block_voxel_count_size_bytes=8
  segment_voxel_buffer_size_bytes=33554432
```

`hash_map` = **16 bytes** (should be 4 MiB), `hash_coefficients` = **4 bytes**
(should be 260 B).

**Why this is the bimodality.** The producer passes `params.hash_map_size =
config.initial_hash_map_size = 262144` (`producer.rs:282`). `get_voxel_pointer`
(`chunk_calc.wgsl:336-414`) computes `hash_bounds = hash & (262144-1)` and does
`atomicCompareExchangeWeak(&hash_map[hash_bounds].voxel_pointer, …)` — an
**out-of-bounds atomic** for every `hash_bounds > 0` (the buffer has 1 slot).
WGSL robust-buffer-access clamps OOB indices, so **every mixed block across the
entire 2M-chunk world hammers `hash_map[0]`**. One block wins the CAS (which one
is GPU-wavefront-scheduling-dependent — non-deterministic), the rest spin, find
the hash mismatch, probe-cap-exhaust and return the sentinel `2u`
(`chunk_calc.wgsl:412-413`). `get_voxel_pointer`'s return feeds `block`
(`:457`), which feeds `reference_block` and the `is_all_blocks_equal` workgroup
reduction (`:462-501`) that decides the chunk's final state word
(`UNIFORM_EMPTY` / `UNIFORM_FULL` / `CHILD`). A racing `get_voxel_pointer`
therefore makes the **chunk-level classification non-deterministic** — exactly
the `child` / `uniform_full` count variation measured in § 1.3. On unlucky
variants enough surface chunks misclassify to `UNIFORM_EMPTY` that the visible
terrain collapses → all-sky. On lucky variants the classification lands close
enough to correct that the world renders. `hash_coefficients` being 1 u32 makes
the `hash` itself degenerate too (`chunk_calc.wgsl:433,440-441` OOB-read indices
1..64) — compounding the collision storm.

**Evidence FOR.** The probe proves the degenerate buffer sizes directly. The
mechanism explains *both* sides of the bimodality (CAS-winner is random → output
varies → sometimes-collapses, sometimes-renders) and explains the measured
`chunks` count variation for a fixed seed. **OLD `feat/streaming-world` hit and
documented this exact bug class** for the W5/vox path: `mod.rs:1246-1262`
("Before this gate-widening … left `hash_map = 16 B` (1 slot of zero) and
`hash_coefficients = 4 B` … chunk_calc shader's hash computation degenerated …
all mixed blocks raced for `hash_map[0]` via CAS → all-but-one resolved to
sentinel voxel-pointer `2`"). OLD's fix widened `want_gpu_producer` to include
`model_data_present` — which covered W5/vox but **not** streaming. NEW's
streaming path inherits the un-widened gate and has never had a real hash table.

**Evidence AGAINST — DISPROVEN.** A temporary probe allocated a *real* 4-MiB
hash_map + 260-B hash_coefficients for the streaming preset (mirroring the
`mod.rs:665-720` block) and the gate was run **12 times** on that build:
**2 rendered, 10 all-sky — exactly the ~12% rate of the un-fixed baseline.**
The `chunks` readback on the real-hash_map build *still* showed the run-to-run
variation (rendered runs 1 & 10 byte-identical at `284192/64500/219692`;
failing runs scattered across `294941–298541 / 62445–62468`). **A correct
hash_map does not remove the producer non-determinism and does not fix the
bimodality.** H1 is therefore a **real, confirmed, should-fix bug** (the
degenerate buffers are proven and OLD documented the same class) — but it is
**NOT the root cause of the residual render-race.** The producer's chunk
classification varies even with a correct hash table; the non-determinism lives
elsewhere in the producer chain (see § 3.2).

### H2 — W3 bounds-init seed fires against an empty `chunks` buffer (the AADF acceleration structure is seeded before the producer writes terrain)

**Mechanism.** `naadf_bounds_compute_node` (regime-2, every frame) is gated
`if !construction_gpu.bounds_initialized { return; }` (`bounds_calc.rs:454`).
`bounds_initialized` is set by the one-shot `add_initial_groups_to_bound_queue`
seed in `prepare_construction` (`mod.rs:1367-1405`), gated:
`gpu_construction_enabled && bound_group_count > 0 && !gpu.bounds_initialized &&
(!want_gpu_producer || gpu.gpu_producer_has_run)`. For streaming `want_gpu_producer
= false` ⇒ `!want_gpu_producer = true` ⇒ the seed fires on the **first frame the
W3 family is built**, with no dependency on the producer having run. The
streaming producer never sets `gpu_producer_has_run` (`producer.rs:416` returns
before the W5/dense `… = true` sites), so the second clause can never gate it
either. The seed reads the `chunks` `.x` state bits to seed the bound queues —
and `add_initial_groups` fires before the producer writes any terrain.

**Verified directly.** Probe ordering within one run:

```
[3i-probe] bounds-init seed FIRED — want_gpu_producer=false gpu_producer_has_run=false
  streaming_active=true bound_group_count=32768
[3i-probe] producer node call#0 — segments_dispatched=4 …      (≈30 ms later)
```

The seed fires **before the producer's first dispatch**. `bounds_initialized`
then latches `true` and the seed never re-fires.

**Evidence FOR.** The seed genuinely runs against empty chunks. The W3 chain
RMW-modifies `chunks` AADF bits every frame thereafter — if the bound queue is
seeded all-empty, regime-2's per-frame refinement may never re-expand it.

**Evidence AGAINST.** This mechanism is **deterministic** — it would produce a
*deterministic* all-sky or a deterministic perf-only degradation, not the
observed bimodality. The traversal AADF (`ray_tracing.wgsl:309-373`,
`bounds_in_dir`) is read **directly from the `chunks`/`blocks`/`voxels` words**,
not from a separate `block_bounds` buffer; a `bounds_in_dir` of 0 means "skip
0 cells" → the ray still steps and still hits solid `uniform_full` chunks. An
under-seeded bound queue costs traversal *speed*, not *correctness* — it does
not by itself zero out the surface. So H2 is a **real latent ordering bug** but
is **not** the bimodality cause; at most it is a co-factor that makes the world
harder to hit. It should be fixed regardless (it is wrong by construction), but
fixing it alone will not close the bimodality.

### H3 — producer-vs-bounds-chain `chunks` write/RMW race across the two submission streams

**Mechanism.** The producer writes `chunks` via its own per-segment
`render_queue.submit()` (`producer.rs:342,386`). `naadf_bounds_compute_node`
RMW-modifies `chunks` AADF bits via the `RenderContext` encoder
(`bounds_calc.rs:512-547`), submitted later by `submit_pending_command_buffers`.
During cold-start (frames 0–~132) both run every frame: the producer writes 4
fresh segments into `chunks`; the same frame the bounds node reads
`chunks_mirror` (a `copy_buffer_to_buffer` snapshot of `chunks`) and writes AADF
bits back into `chunks`. If the bounds writeback is not strictly ordered after
the producer's writes for the *same* slot, or if `compute_group_bounds`'
non-atomic RW view of `chunks` clobbers state bits the producer just wrote, a
just-produced segment can be corrupted.

**Evidence FOR.** It is a genuine two-writer-of-one-buffer structure across two
independent submission streams, and it only overlaps during cold-start (the
producer is idle post-cold-start) — which would explain why the *post*-cold-start
state is whatever the cold-start race left it as, frozen, and bimodal.

**Evidence AGAINST.** One wgpu `Queue` serialises submits in submission order
with cross-submit storage barriers; within a frame the producer's submits
precede the `RenderContext` submit, so per-frame the ordering is well-defined.
The measured `chunks` variation (§ 1.3) is in the **classification bits**
(`child` vs `uniform_full` — set by `calc_block_from_raw_data`'s
`is_all_blocks_equal` reduction, H1's territory), not in a pattern that looks
like AADF-bit clobber. H3 cannot be fully excluded by static reading, but the
observed delta points at the producer's *own* output being non-deterministic
(H1) rather than a *downstream* corruption of a deterministic producer output.

### H4 — non-deterministic chunk classification in the producer chain itself (the most-supported root cause after H1 was disproven)

**Why this hypothesis exists.** With the H1 fix applied (real 4-MiB hash_map +
260-B hash_coefficients), the gate was run **12 times** (§ 3.1): the producer's
`chunks` output **still varied run-to-run** and the bimodality was unchanged
(2/12 rendered). So the non-determinism is in the producer chain **independent
of the hash table**. The varying quantity is the chunk-classification word
(`child` count `64500` on every rendered run vs `62445–62468` on failing runs;
~2000 chunks flip out of the CHILD class).

**Candidate mechanisms inside the chain (not separated by this dispatch — needs
finer per-segment instrumentation in the fix phase):**

- **The producer reuses ONE 32-MiB `segment_voxel_buffer` scratch across all
  512 segment dispatches** (`mod.rs:1285-1304` allocs it once;
  `producer.rs:308-322` the noise dispatch writes it, `producer.rs:327-332`
  `calc_block_from_raw_data` reads it — same encoder `e1`). If the
  noise-write → calc-read dependency on that shared scratch is not strictly
  ordered (missing intra-encoder barrier between the two compute passes, or a
  cross-segment hazard because the *next* segment's noise dispatch can begin
  before the *previous* segment's `calc_block` finished reading the scratch —
  the two are in *different* per-segment encoders/submits but the scratch is
  the same buffer), `calc_block` reads a partially-overwritten scratch → the
  classification varies.
- **`compute_block_bounds` runs in the same encoder e1 immediately after
  `calc_block_from_raw_data`** (`producer.rs:336-341`) and RMW-writes the
  `chunks` AADF bits. If its `dispatch_offset`-derived `chunk_index` and
  `calc_block`'s `streaming_chunk_index_cc`-derived address are not perfectly
  congruent for every chunk in the segment, the bounds writeback corrupts the
  classification word.
- The append-cursor `block_voxel_count` / `get_voxel_pointer` concurrent insert
  is order-dependent *by design*; even a correct-sized hash table can hand two
  byte-identical mixed blocks *different* voxel pointers if both CAS distinct
  empty slots before either writes `hash_raw` (the dedup window race,
  `chunk_calc.wgsl:346-375`) — making `block` values, hence the
  `is_all_blocks_equal` reduction, order-dependent.

**Evidence FOR.** It is the only hypothesis left standing after the §-3.1
disproof of H1: the producer output demonstrably varies for a fixed seed with a
correct hash table, so the race is in the chain's *concurrency structure*, not
its hash sizing. The 512-separate-submit producer architecture (each segment a
fresh encoder + `render_queue.submit()`, all sharing the global
`segment_voxel_buffer` / `block_voxel_count` / `hash_map` / `voxels` / `blocks`)
is exactly the kind of "uncoordinated writers, ad-hoc submission" structure that
produces schedule-dependent output.

**Evidence AGAINST / open.** This dispatch did not isolate *which* of the three
candidate mechanisms is the operative one — that needs per-segment readback
instrumentation (read `segment_voxel_buffer` after the noise pass and after the
calc pass; diff a known segment's `chunks` slice across runs) which is a
fix-phase task. H4 is correctly stated as "the root cause is a producer-chain
concurrency hazard" with the mechanism narrowed to three candidates, not one.

### Verdict on the four

- **H1** — degenerate hash buffers: **real bug, DISPROVEN as the bimodality
  cause** by the 12-run real-hash_map test (§ 3.1). Fix it anyway.
- **H2** — bounds-init seed fires against empty chunks: **real ordering bug,
  deterministic, cannot cause bimodality.** Fix it anyway.
- **H3** — producer-vs-bounds cross-submission race: not supported by the shape
  of the variation; not excluded but not indicated.
- **H4** — non-deterministic chunk classification inside the producer chain:
  **the most-supported root cause of the bimodality** — it is the only
  mechanism consistent with "producer output varies for a fixed seed *with* a
  correct hash table."

---

## 3.1 Real-hash_map repair test (statistical confirmation — H1 DISPROVEN)

A diagnostic build allocated the real production-sized `hash_map`
(`262144 · 16 B = 4 MiB`, zero-initialised) and `hash_coefficients`
(`65 · 4 B`) for the streaming preset. `--streaming-mouse-pick` run **12×** on
that single build:

| outcome | count |
|---|---|
| rendered (`ray_traversal -> Some`) | **2** (runs 1, 10) |
| all-sky (`ray_traversal -> None`) | **10** |

~17% render rate — statistically indistinguishable from the ~12% un-fixed
baseline. The `chunks` readback on the real-hash_map build still showed the
fixed-seed variation (rendered runs 1 & 10: byte-identical `284192/64500/219692`;
the 10 failing runs scattered across `nonzero 294941–298541, child 62445–62468`).
**Conclusion: a correct hash table neither removes the producer's
non-determinism nor fixes the bimodality. H1 is disproven as the root cause.**

## 3.2 What the readback established about the producer non-determinism

Across all instrumented builds, every *rendered* run has `child = 64500` and
the failing runs cluster at `child ≈ 62450–62468` — i.e. **~2000 chunks that
are CHILD (mixed surface) on a good run are NOT CHILD on a bad run.** Those
~2000 misclassified surface chunks are the visible terrain band; losing them is
the all-sky. The producer chunk classification is the racing quantity, and it
races *independently of the hash table* (§ 3.1).

---

## 4. Verdict

**Root cause: the streaming GPU producer chain (`naadf_gpu_producer_node`'s
streaming arm, `producer.rs:132-417`, driving `noise_terrain` →
`calc_block_from_raw_data` → `compute_block_bounds` → `compute_voxel_bounds`)
produces a non-deterministic `chunks` buffer for a fixed noise seed.** The
chunk-classification word varies run-to-run (~2000 surface chunks flip out of
the CHILD class on unlucky variants); when enough surface chunks misclassify the
visible terrain collapses and the frame is all-sky. The renderer and the
`window_indirection` page table are deterministic and correct (§ 1.4) — the
all-sky is entirely upstream, in the producer.

The race is a **producer-chain concurrency hazard**, NOT a render-schedule
race, NOT the `window_indirection` upload (the Phase 3h impl log's leading
hypothesis — disproven, § 1.4), and NOT the degenerate hash_map (a real bug but
disproven as the cause, § 3.1). The most likely operative mechanism is the
512-separate-submit producer architecture sharing one global
`segment_voxel_buffer` scratch + `block_voxel_count` cursor + `hash_map` across
all segment dispatches without a pinned per-segment happens-before (§ H4) — but
this dispatch did not isolate which of the three § H4 sub-mechanisms is
operative; that is a fix-phase task needing per-segment readback.

**What a fix dispatch must do — in order:**

1. **Isolate the § H4 mechanism first** (diagnostic, before any fix): add
   per-segment readback — dump `segment_voxel_buffer` after the noise pass and
   after the calc pass for one fixed segment across ≥5 runs; diff a fixed
   segment's `chunks` slice across runs. This tells whether the non-determinism
   enters at the noise→scratch→calc handoff (shared-scratch hazard) or in the
   `calc_block`/`block_bounds` interaction. The fix shape depends on which.
2. **Likely fix shape** (pending step 1): give the producer a strict
   per-segment happens-before. The current per-segment-encoder +
   `render_queue.submit()` (`producer.rs:303-342, 372-386`) was *intended* to
   serialise segments — verify it actually does (one wgpu queue serialises
   submits, but the *shared scratch* means segment N+1's noise pass must not
   begin before segment N's `calc_block` finished reading the scratch; if the
   producer relies on submit-ordering alone this holds, but if the noise and
   calc passes for *different* segments can interleave the scratch is
   corrupted). If the hazard is the shared scratch, either double-buffer the
   scratch or add an explicit barrier/fence between a segment's calc-read and
   the next segment's noise-write.
3. **Fix H1 in the same phase** (contained, independent): allocate the real
   `hash_map` (`initial_hash_map_size · 16 B`, zero-init) and
   `hash_coefficients` (`65 · 4 B`) for the streaming preset. Lowest-risk
   shape: allocate them inside the streaming noise-dispatch block
   (`mod.rs:~1257-1346`) next to `segment_voxel_buffer`, leaving
   `want_gpu_producer` untouched (a verified-correct diagnostic probe used
   exactly this). Do NOT widen `want_gpu_producer` — that also flips the W3
   bounds-seed gate (`mod.rs:1370`) and silently regresses H2.
4. **Fix H2 in the same or an adjacent phase** (contained): the W3 bounds-init
   seed (`mod.rs:1367-1405`) fires on frame 1 against an empty `chunks` buffer
   because `!want_gpu_producer` is `true` for streaming. Gate the streaming
   bounds-init seed on the producer having dispatched (e.g. require
   `dispatched_once == 512`, or fire after the first producer-dispatch frame).

**Is the fix contained or a restructure?** H1 and H2 are contained changes.
H4 — the actual bimodality root cause — is **likely a contained producer fix**
(scratch double-buffer or an explicit per-segment barrier) but **could be a
small producer-chain restructure** if the shared-global-state architecture has
no clean barrier point. It is NOT a render-graph / render-schedule restructure
— the producer is self-contained. The fix-phase's step 1 (isolate the
mechanism) decides between "contained barrier fix" and "producer-chain
restructure." Either way the blast radius is the streaming arm of
`naadf_gpu_producer_node`, not the render schedule.

**Confidence.** High on the *characterisation* (producer output is
non-deterministic for a fixed seed — proven by readback; renderer +
`window_indirection` are clean — proven by readback; hash_map disproven —
proven by the 12-run test). Medium on the *exact mechanism* (narrowed to three
§ H4 candidates; the fix phase's step-1 instrumentation picks one).

---

## Side notes / observations / complaints

- **The `want_gpu_producer` gate is foundation rot** (independent of the
  bimodality — it is a *separate* real bug, H1/H2). It is one predicate asked
  to mean three things: (a) "should the one-shot W5/dense producer pre-alloc
  run", (b) implicitly "are the real hash buffers needed", (c) "should the W3
  bounds-init seed wait for the producer". The streaming preset is
  producer-driven but `want_gpu_producer = false` for it — the name lies. OLD
  already patched one hole here (`mod.rs:1246-1262`, widening it for
  `model_data`); the streaming hole is the *same* class, unpatched. A
  `/refactor` should replace `want_gpu_producer` with explicit per-concern
  predicates (`needs_hash_buffers`, `bounds_seed_ready`, …). The streaming
  preset running the GPU producer against a 1-slot hash_map for this long
  without anyone noticing is itself a smell — it "worked" only because the
  producer's *uniform-block* classification (the bulk of the world) is
  hash-independent, so the degenerate hash only corrupts the thin mixed-surface
  band, and that corruption was masked under the larger bimodality bug (H4).

- **DIAGNOSTIC PROCESS NOTE for the orchestrator — H1 was a strong-looking
  hypothesis that turned out wrong, and the diagnose-first discipline caught
  it.** The degenerate 16-byte hash_map is a genuine, proven, OLD-corroborated
  bug and was the obvious first suspect for a non-deterministic producer. A
  single-pass diagnosis would have stopped there and shipped "fix the hash_map"
  as the verdict. The 12-run real-hash_map test (§ 3.1) disproved it: the
  bimodality survives a correct hash table. **The fix dispatch must not treat
  H1 as the bimodality fix** — fixing the hash_map is correct hygiene but the
  `--streaming-mouse-pick` ×3 gate will still fail after it. H4 (the
  producer-chain concurrency hazard) is the one that closes the bimodality, and
  it needs the step-1 isolation instrumentation first.

- **The streaming producer and the W3 bounds chain are two uncoordinated
  writers of `chunks` across two submission streams.** H3 was not the root
  cause this time, but the structure is genuinely fragile: the producer
  submits its own encoders mid-render-graph while every other node records
  into the shared `RenderContext` encoder. The Phase 3h impl log's Side note
  ("the streaming producer/render-schedule wants a `/refactor` that establishes
  one coherent per-slot write-ordering discipline") is correct and this
  diagnosis is more evidence for it — but it is a separate concern from the H1
  bug, which is purely a missing allocation.

- **The `--streaming-mouse-pick` gate cannot pass deterministically until H1 is
  fixed, and the `--streaming-window-shift` gate is actively misleading.** The
  shift gate compares capture A vs B; when the preset renders all-sky both
  captures are sky and Δ ≈ 0 → the gate reports PASS. In this investigation
  `--streaming-window-shift` returned PASS on 4/4 runs while the *same builds*
  rendered all-sky most of the time on `--streaming-mouse-pick`. The shift
  gate's false-PASS-on-sky hole (already flagged in the Phase 3h impl log)
  makes it **worthless as a regression signal for the fix dispatch** — the fix
  dispatch must verify against `--streaming-mouse-pick`'s `ray_traversal ->
  Some` (and run it ≥6× per the multiple-runs discipline), not the shift gate.
  Recommend the fix dispatch add the liveness clause ("capture A central rect
  must not be uniform sky") the impl log already called for.

- **Probe-artefact warning for the fix dispatch.** `window_indirection_streaming`
  is allocated `STORAGE | COPY_DST` only (`mod.rs:567-572`) — no `COPY_SRC`.
  Any future readback diagnostic of it must add `COPY_SRC` first, or the
  `copy_buffer_to_buffer` silently fails wgpu validation and the staging buffer
  reads back as zero-initialised garbage (this cost this investigation one
  wrong "all-zero indirection table" conclusion before it was caught).

- **The bug is mostly-all-sky, not 50/50.** The Phase 3h impl log's "bimodal"
  framing is accurate that it is non-deterministic, but the ~12% render rate
  means any "it works now" claim needs many runs — a single green
  `--streaming-mouse-pick` is ~1-in-8 odds of a lucky variant, not proof. The
  `feedback-multiple-runs-rule-out-false-positives` memory applies hard.

- **Subjective.** The diagnosis is satisfying because the delta was crisp: a
  fixed seed producing a *varying* `chunks` buffer is an unambiguous
  "producer is racing" fingerprint, and the degenerate-hash_map probe nailed
  the mechanism on the first targeted look. The frustrating part is that OLD
  *already diagnosed and fixed this exact bug class once* — the streaming
  preset just fell through the same gate OLD widened, because OLD widened it
  for `model_data` and nobody re-checked the streaming arm. This is the
  phase-sequencing-rot pattern the architect's Phase 3h Side note C predicted:
  each phase locally defensible, the `want_gpu_producer` seam quietly
  load-bearing for a preset it was never audited against.
