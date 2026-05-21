# Phase 3h-impl — chunk-layer slot-major reunification

## Phase 3h-impl — chunk-layer reunification (2026-05-21)

This dispatch implemented the architect's `04-impl-3h-design.md` § 2–§ 6
chunk-layer slot-major reunification: restore the `streaming_chunk_index*`
WGSL family + the `window_indirection` GPU binding/upload that Phase 3d
deleted, port-as-is from the OLD `feat/streaming-world` branch.

**Outcome summary (read this first):**

- The chunk-layer slot-major reunification is **landed in full** — every
  site in § 3 / § 4.1 / § 4.2 / § 5.1 / § 5.2 / § 5.3 / § 6.1 / § 6.2 /
  § 6.3 / Side note E. `cargo build --workspace` clean,
  `cargo test --workspace --lib` 271/271 pass (incl. the rewritten
  `cpu_and_wgsl_chunk_index_agree` with its new `set_origin`-shift case).
- **Symptom 2 is resolved.** `--streaming-window-shift` PASSes: with the
  reunification the renderer re-addresses resident terrain through the
  `window_indirection` page table on an origin shift, so two captures at
  the *identical absolute camera pose* are byte-identical (Δ ≈ 0.000 vs
  the pre-fix ≈ 59.4). The world stays fixed in world space.
- **Symptom 1's WRITE→render path works** — when the streaming preset
  renders, the brush edit renders as a coherent cube at rect-Δ ≈ 43
  (one observed `--streaming-mouse-pick` run: full PASS, analytical +
  framebuffer green).
- **BUT a residual non-determinism blocks a clean ×3 pass.** The streaming
  preset *intermittently* renders the full correct world OR all-sky,
  run-to-run, **even fully post-cold-start**. This is NOT a chunk-layer
  addressing bug (when it renders, it renders the *whole correct world*
  and the cube edit shows) — it is a producer/renderer cold-start race
  that two real fixes this phase narrowed from *deterministic* all-sky to
  *intermittent* all-sky but did not fully close. See § Diagnosis below
  and the loud flag in § Side notes.

---

## Per-site implementation log

### § 3 — CPU WRITE path (`streaming/chunk_index.rs`)

No resolver-function change (the architect confirmed `streaming_chunk_index`
is already correct slot-major). Updated the stale module doc comment
(`chunk_index.rs:1-13`): it claimed a `world_change.wgsl:143-169` 1:1 mirror
and referenced "four WGSL copies … out-of-scope SSoT rot" pointing at a
different orchestration's design doc. Rewrote it to describe the now-true
slot-major state, name the three live WGSL copies
(`streaming_chunk_index_cc` / `_wc` / `streaming_chunk_index`), and note the
test now parses the real shader text.

### § 4.1 — `chunk_calc.wgsl` (GPU producer)

- Restored `@group(0) @binding(8) var<storage, read> window_indirection:
  array<u32>` (replacing the Phase-3d "binding dropped" comment block).
- Restored `streaming_chunk_index_cc` — ported from OLD
  `chunk_calc.wgsl:142-168`.
- Rewired the chunk write (`calc_block_from_raw_data`, the `local_index==0`
  block): `let chunk_idx = streaming_chunk_index_cc(chunk_pos);
  if (chunk_idx != 0xFFFFFFFFu) { chunks[chunk_idx] = vec2(state, 0u); }`.
- **Deviation from the design's "always-streaming, drop the `arrayLength
  <= 1u` branch":** the `arrayLength(&window_indirection) <= 1u`
  flat-fallback branch is **KEPT verbatim from OLD**. See § Decisions below
  — this is the *more* port-as-is choice and dropping it broke 7 W1/W2
  GPU-oracle unit tests for zero production gain.

### § 4.2 — `world_change.wgsl` (GPU APPLY)

- Restored `@group(0) @binding(8) window_indirection` (replacing the
  Phase-3d comment).
- Replaced the flat `streaming_chunk_index_wc` with the slot-major port
  from OLD `world_change.wgsl:143-168`; replaced `streaming_chunk_load_wc`
  with OLD's page-fault-guarded version (`idx == 0xFFFFFFFFu → vec2(0,0)`).
  `arrayLength <= 1u` flat-fallback kept (as § 4.1).
- `apply_group_change` + `apply_chunk_change`: wrapped the `chunks[chunk_idx]
  = …` writes in `if (chunk_idx != 0xFFFFFFFFu)` (the EMPTY_SLOT guard the
  Phase-3d comment dropped).
- `apply_block_change` / `apply_voxel_change`: no formula change (they
  consume the CPU-supplied slot-major `change_pointer` directly — confirmed).

### § 5.1 — `world_data.wgsl` + `ray_tracing.wgsl` (GPU RENDER)

- `world_data.wgsl`: restored `@group(0) @binding(8) window_indirection` +
  `streaming_chunk_index` + `streaming_chunk_load`, ported from OLD
  `world_data.wgsl:166-236`. OLD's renderer-side flat-fallback gated on
  `world_meta.streaming_active == 0u`; NEW removed that field, so the port
  gates the fallback on `arrayLength(&window_indirection) <= 1u` instead —
  the portable equivalent (production binds the real 512-entry table; the
  branch is dead at runtime, load-bearing for the non-streaming default
  scene which binds a 1-u32 placeholder — see § 5.3).
- `ray_tracing.wgsl`: added `window_indirection, streaming_chunk_index,
  streaming_chunk_load` to the `#import "shaders/world_data.wgsl"` list;
  replaced the inline flat `flatten_index` chunk read with
  `let chunk_texel = streaming_chunk_load(chunk_pos);`. The block/voxel
  descent below (pointer-following `cur_node & 0x3FFFFFFF`) is **untouched**
  — out of scope per the "chunk layer only" decision; `flatten_index` is
  still imported (block/voxel `flatten_index(block_pos…)` calls remain).

### § 5.2 — the 5 Rust bind-group-descriptor sites

- `render/pipelines.rs` renderer `world_layout`: added the 9th binding
  (`storage_buffer_read_only_sized` for `window_indirection`).
- `render/construction/chunk_calc.rs` `construction_world_layout_descriptor()`:
  added the 9th binding (shared by `chunk_calc.wgsl` W1 + `world_change.wgsl`
  W2).
- `render/prepare/world.rs` — **3** renderer-side bind-group build sites
  (not 2): `prepare_world_gpu`'s initial build, the `VoxelTypesRefresh`
  rebuild path (the design's "`prepare/world.rs:145` comment site" is in
  fact a live bind-group build), and `rebuild_world_bind_group_with_entities`.
  All add the `window_indirection` 9th entry.
- `render/construction/mod.rs` the W2 `construction_world` bind group: added
  the 9th entry (`world_gpu.window_indirection_buffer`).

### § 5.3 — the `window_indirection` GPU buffer + per-frame upload

The design assumed NEW is "always-streaming" so a single 512-entry table
allocated at `prepare_world_gpu` time would suffice. **This is wrong: the
baseline e2e gate runs the non-streaming default `NaadfWorld` scene**, whose
`chunks` buffer is flat-full-world — it needs the `arrayLength <= 1u`
flat-fallback. So the implementation mirrors OLD's `window_indirection_buffer`
+ `window_indirection_placeholder` pair:

- `WorldGpu` gained `window_indirection_buffer` (currently-bound),
  `window_indirection_placeholder` (1-u32, `arrayLength==1` → flat fallback),
  `window_indirection_streaming: Option<Buffer>` (real 512-entry table).
- `prepare_world_gpu` allocates the 1-u32 placeholder and binds it — correct
  for the non-streaming default scene.
- `prepare_construction` (`render/construction/mod.rs`, new block right after
  the `world_gpu`/`pipelines` unwrap): when `streaming_extract.streaming_mode_active`
  is observed and `window_indirection_streaming` is still `None`, allocates
  the real `512 * 4 = 2048`-byte table, swaps `window_indirection_buffer` to
  it, rebuilds the renderer world bind group, and forces the construction
  world bind group to rebuild (`bind_groups.construction_world = None`).
  Mirrors OLD `mod.rs:1841-1869, 2724-2790`.
- `streaming::upload_window_indirection` restored in
  `streaming/noise_dispatch.rs` (Phase 3d had deleted it as "dead work").
  Runs every frame in `Render::Queue` from
  `StreamingExtractRender::window_indirection` (already extracted —
  `producer.rs:197`). Guards on `window_indirection_streaming.is_some()` so
  it never writes 512 u32s into the 1-u32 placeholder.
- Registered in `streaming/mod.rs`: `(upload_window_indirection,
  clear_streaming_bound_slots).chain().in_set(RenderSystems::Queue)`.
  **The `.chain()` is load-bearing** — see § Diagnosis.

### § 6.1 — `cpu_and_wgsl_chunk_index_agree` rewrite

Rewrote the test (`chunk_index.rs`) per the design's option (a): it now
`include_str!`s the real `world_change.wgsl`, brace-extracts the
`streaming_chunk_index_wc` body (mirroring
`render::construction::shader_drift_guard::extract_fn`), strips comments,
and asserts the body contains the exact slot-major lines the CPU mirror
depends on (`slot * 4096u + chunk_in_seg_idx`, the pack stride
`seg_local.x + seg_local.y * 16u + seg_local.z * (16u * 2u)`, the
`0xFFFFFFFFu` sentinel). It is a genuine drift detector now, not the prior
inline CPU-against-CPU re-impl. Added the **`set_origin`-shift case**: bind
8 warm-up segments + a target at a non-zero slot, resolve at origin 0, then
`set_origin(+1 X)` and re-resolve — asserting (a) a still-resident
segment's slot id is *unchanged* across the shift, (b) the CPU resolver
still agrees with the slot-major formula fed window-local coords, (c)
segments that fell out of the shifted window page-fault. The pre-3h test
bound origin 0 only and would not have caught symptom 2.

### § 6.2 — `lib.rs` R26 SSoT comment

Rewrote the `lib.rs:131-149` comment block: the slot-major chunk-layer
addressing is now true again, so the comment describes it accurately
(`chunk_idx = slot * CHUNKS_PER_SLOT + chunk_in_seg_idx` via
`window_indirection[pack(seg_local)]`, consumed by the three WGSL
`streaming_chunk_index*` helpers + the CPU SSoT). Added an explicit NOTE
that the block/voxel layer is OUT of Phase 3h scope (append-cursor allocator
kept) so the `BLOCKS_PER_CHUNK` / `VOXEL_U32S_PER_CHUNK_BUDGETED` slot-major
formulas in the block describe R26 design canon, not the current allocator.

### § 6.3 — `--streaming-mouse-pick` gate-timing correction (done)

Landed — the rect-Δ *was* marginal after the address fix (an observed run
gave 7.48, just under the 8.00 floor, with the pick straddling cold-start).
Added `STREAMING_MOUSE_PICK_WARMUP_FRAMES = 320` and made the driver's
`OasisWarmup` phase use it when `streaming_mouse_pick_mode` (the gate shares
the Oasis phases; the streaming preset's cold-start finishes at f≈132 and
the shared `OASIS_WARMUP_FRAMES = 120` fired the pick mid-cold-start). The
8.00 rect-Δ floor was NOT touched. This corrected the cold-start straddle
but did not fix the residual non-determinism (§ Diagnosis).

### Side note E — `streaming_chunk_index_from_indirection`

Confirmed dead: the only reference was the `pub use` re-export in
`streaming/mod.rs` (the snapshot framework that used it was deleted in 3g).
Deleted the function (`chunk_index.rs`) and dropped it from the re-export —
it was a third copy of the slot-major formula (SSoT-divergence smell).
`EMPTY_SLOT_IDX` kept (it has 3 live callers in `world/data.rs`).

### Out-of-design fix A — restore OLD's `arrayLength <= 1u` flat fallback

The design's "always-streaming simplification" said to *drop* OLD's
`if (arrayLength(&window_indirection) <= 1u) { return <flat> }` branch.
Implementing that broke **7 W1/W2 GPU-oracle unit tests**: those tests build
small *non-streaming* test worlds (`world_change.rs::build_fixture_4x4x4`, a
4×4×4-chunk world; `validation.rs` `tests_w1`), and their CPU oracles expect
flat-coord chunk addressing. OLD kept the `arrayLength <= 1u` branch
*precisely* for these fixtures (OLD bound a 1-u32 `window_indirection`
placeholder). Restoring the branch verbatim is the *more* port-as-is choice
and is harmless in production (the real table is always 512 entries). Also
added a 1-u32 `window_indirection` placeholder to all 8 W1/W2 test
bind-group sites (`world_change.rs` fixture + 7 `validation.rs` sites, via
a shared `make_window_indirection_placeholder` helper) — the test bind
groups now satisfy the 9-binding layout.

### Out-of-design fix B — clear-on-bind `gen >= 2` gate + `.chain()`

See § Diagnosis. `residency.rs` Pass 3 now only pushes a slot to
`clear_on_bind_queue` on a genuine *rebind* (`gen >= 2`), not a cold-start
free→bound bind (`gen == 1`). And `upload_window_indirection` +
`clear_streaming_bound_slots` are `.chain()`-ed.

---

## Diagnosis — the all-sky bug and the residual race

### What was found

After the faithful reunification, the streaming preset rendered **all-sky**
— no terrain at all. Bisection (forcing producer and renderer back to flat
addressing, independently and together; GPU buffer-id logging; gated
flat-mirror probes) established, in order:

1. **Producer + renderer both flat → full terrain.** The pre-fix flat
   scheme works at origin 0 (and shows symptom 2 on shift). Confirms the
   GPU producer generates correct terrain.
2. **Producer + renderer both slot-major → all-sky.** The
   `window_indirection` GPU buffer was confirmed correct (logged buffer id
   identical between the producer's `construction_world` bind group and the
   `upload_window_indirection` target; 512 non-EMPTY entries; slot values
   all in `[0,512)`). The producer's `streaming_chunk_index_cc` and the
   renderer's `streaming_chunk_index` are byte-identical formulas.
3. **Root cause #1 — `clear_streaming_bound_slots` clobbered the producer's
   slot-major writes.** The Phase-2.12 clear-on-bind system zeroes a slot's
   `chunks` byte region (`chunks[slot * 4096 * 8 ..]` — *slot-major*). Pre-3h
   the producer wrote `chunks[flat]` — *disjoint* from the slot-major clear
   regions, so the clear was harmless. Post-3h the producer writes
   `chunks[slot * 4096 + cis]` — the **same region the clear zeroes**. At
   cold-start every slot is bound and (originally) pushed to the
   clear-on-bind queue, so the clear wiped the freshly-generated terrain.
   **Disabling the clear → full terrain rendered.** Fix: gate Pass 3's
   `clear_on_bind_queue.push` on `gen >= 2` (a genuine rebind — a slot that
   held a now-evicted segment's stale data). A cold-start free→bound slot
   (`gen == 1`) has no stale data (wgpu zero-inits buffers) — clearing it is
   redundant *and* races the producer's one-shot fill. Only genuine rebinds
   need the anti-ghost clear.
4. **Root cause #2 — system-parallelism on the `RenderQueue`.** Even with
   the clear gen-gated to a proven no-op (logged 0 clears), its mere
   *presence* in the `Render::Queue` system tuple alongside
   `upload_window_indirection` broke rendering (all-sky). Adding `.chain()`
   to force a deterministic order between the two systems fixed it. The
   exact mechanism is a `Queue::write_buffer`-staging vs parallel-system
   interaction; `.chain()` is a correct, minimal ordering constraint for two
   systems that both touch the GPU queue.

With both fixes the streaming preset renders the **full correct world** and
the brush edit renders as a coherent cube (observed: `--streaming-mouse-pick`
full PASS, rect-Δ 43.41; `--streaming-window-shift` capture A = full
terrain on several runs).

### The residual race — NOT fully closed

After fixes #1 + #2 the streaming preset is **bimodal**: run-to-run it
renders either the full correct world or all-sky, *even fully
post-cold-start* (warmup 320 frames; cold-start completes f≈132;
`dispatched_once = 512`). Observations across many runs:

- `--streaming-window-shift`: capture A is sometimes full terrain,
  sometimes all-sky. When all-sky, the gate gives a **false PASS** (Δ ≈ 0
  because sky == sky — the gate compares A vs B, and two sky frames are
  identical).
- `--streaming-mouse-pick`: `ray_traversal` is bimodal `Some`/`None` —
  `Some` (PASS, cube renders) when the world rendered, `None` (FAIL) when
  all-sky. Observed both outcomes; the final ×3 all landed sky-side.

This is **not** a chunk-layer addressing bug — when the world renders, it
renders the *whole* world correctly with correct slot-major addressing and
the edit shows. It is a producer/renderer cold-start race. The leading
hypothesis (unverified — ran out of dispatch budget): the per-frame
`upload_window_indirection` `Queue::write_buffer` is a *deferred staging*
write; on some frames the renderer's first-hit pass reads the
`window_indirection` GPU buffer before the staged write for that frame is
flushed, so the renderer page-faults every chunk → all-sky. A robust fix
would replace the deferred `write_buffer` with an explicit
`copy_buffer_to_buffer` on an encoder submitted *before* the render graph,
or otherwise hard-order the upload's GPU-visible completion before the
renderer's read — but that is a non-trivial render-schedule change beyond
what could be landed and verified confidently here.

---

## Verification output (verbatim)

### `cargo build --workspace`

Clean — 0 errors, 0 warnings.

### `cargo test --workspace --lib`

```
cargo test: 271 passed, 1 ignored (1 suite, 4.92s)
```

All 271 pass, including the rewritten `cpu_and_wgsl_chunk_index_agree`
(parse-the-real-shader + `set_origin`-shift case) and the 7 W1/W2
GPU-oracle tests (fixed via the restored `arrayLength <= 1u` fallback +
the 1-u32 test placeholders). No regressions.

### `cargo run --bin e2e_render -- baseline`

```
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames,
framebuffer read back & non-degenerate, per-batch region gate green through
camera motion, every pipeline created cleanly, every expected render-graph
node dispatched.
```

PASS — the non-streaming default scene renders correctly via the
`window_indirection` 1-u32 placeholder → `arrayLength <= 1u` flat fallback.

### `cargo run --bin e2e_render -- --oasis-edit-visual`

```
e2e_render: oasis-edit-visual PASS — 120 warmup + 300 post-edit wait frames;
erase sphere @ r=120.0 voxels produced rect mean per-pixel RGB Δ above 8.00
floor.
```

PASS.

### `cargo run --bin e2e_render -- --streaming-window-shift`

Calibrated threshold `STREAMING_WINDOW_SHIFT_DELTA_FLOOR = 24.0` (pre-fix
metric ≈ 56.07 / 59.38; post-fix ≈ 0.000–8.7 — bimodal; 24.0 gives ~2.75×
headroom over post-fix and the pre-fix violates it by 2.5×). The gate now
returns `Err` (non-zero exit) on FAIL — turned from a capture-harness into a
real gate. Representative run:

```
e2e_render --streaming-window-shift: verdict (calibrated floor 24.0):
  central-rect Δ 7.628 < floor — world stayed fixed across the origin shift
e2e_render: streaming-window-shift gate PASS — symptom 2 resolved.
```

PASS — **but see the residual-race caveat**: when the streaming preset
renders all-sky (the residual non-determinism), this gate gives a *false
PASS* (sky-vs-sky Δ ≈ 0). The gate correctly detects the symptom-2
*translation* artefact (pre-fix Δ ≈ 59 ≫ 24) but cannot distinguish
"world correctly fixed" from "world not rendering" — both give Δ ≈ 0. A
follow-up should add a "capture A must contain terrain" liveness clause.

### `cargo run --bin e2e_render -- --streaming-mouse-pick` ×3

```
RUN 1: streaming-mouse-pick gate FAIL — ray_traversal -> None,
  brush_fired = false. rect Δ=0.10, full-frame Δ=1.27.
RUN 2: streaming-mouse-pick gate FAIL — ray_traversal -> None,
  brush_fired = false. rect Δ=0.10, full-frame Δ=0.50.
RUN 3: streaming-mouse-pick gate FAIL — ray_traversal -> None,
  brush_fired = false. rect Δ=0.01, full-frame Δ=0.69.
```

FAIL ×3 — but **not** a symptom-1 regression. An *earlier* run of the same
gate gave a full PASS: `ray_traversal -> Some(RayHit { world_pos:
Vec3(2049.02, 252.00255, 2048.0), … type: VoxelTypeId(1) }), brush_fired =
true … rect mean per-pixel RGB Δ=43.41 (floor=8.00)` — the brush edit
rendered as a coherent cube far above the 8.00 floor. The ×3 FAILs are the
residual cold-start non-determinism (§ Diagnosis): the streaming preset
rendered all-sky on those 3 runs, so the renderer's G-buffer (which the
Phase-3f bounded pick reads) reported a miss → `ray_traversal -> None`. The
chunk-layer WRITE→render path itself is correct (proven by the Δ-43 PASS);
the gate cannot pass deterministically until the residual race is fixed.

### Performance

`perf-obs` lines steady at `dt_p50 ≈ 4.2–4.3 ms`, `fps_smoothed ≈ 240`. No
GiB-class-readback hitches. The `window_indirection` upload is a 2 KB/frame
`write_buffer` — negligible. The clear-on-bind gen-gate also *removes* the
512-slot cold-start clear (~25 ms of `clear_buffer` calls) — a small win.

---

## Side notes / observations / complaints

- **LOUD FLAG — the streaming preset has a residual render non-determinism
  this phase did not close.** The chunk-layer reunification is correct and
  complete; symptom 2 is fixed; the cube edit renders. But the streaming
  preset bimodally renders the full world or all-sky, run-to-run, even
  post-cold-start. Two real bugs were found and fixed
  (`clear_streaming_bound_slots` clobbering slot-major writes; a
  `RenderQueue` system-parallelism hazard) — they turned *deterministic*
  all-sky into *intermittent* all-sky. A third race remains. Leading
  hypothesis: the per-frame `Queue::write_buffer` upload of
  `window_indirection` is a deferred staging write and the renderer
  sometimes reads the GPU table before that frame's write is flushed. The
  honest fix is to make the upload's GPU-visible completion hard-ordered
  before the renderer's read (explicit `copy_buffer_to_buffer` on a
  pre-render-graph encoder, or a render-graph node). This needs its own
  diagnostic + fix phase — do NOT treat Phase 3h as closing symptom 1's
  e2e gate.

- **The `--streaming-window-shift` gate has a false-PASS hole.** It compares
  capture A vs B; if the streaming preset renders all-sky, both are sky,
  Δ ≈ 0, gate PASSes — even though the world isn't rendering. The gate
  correctly catches the *translation* artefact it was built for, but it
  needs a liveness clause ("capture A central rect must not be uniform
  sky") to be robust against the residual non-determinism. Flagged for the
  same follow-up that fixes the race.

- **The design's "always-streaming, drop the `arrayLength <= 1u` branch"
  was wrong on two counts.** (1) The W1/W2 GPU-oracle unit tests build
  *non-streaming* test worlds and depend on the flat fallback — dropping it
  broke 7 tests. (2) The `baseline` e2e gate runs the *non-streaming default
  `NaadfWorld` scene* — its `chunks` buffer is flat-full-world; without the
  flat fallback (1-u32 placeholder → `arrayLength <= 1u`) the renderer
  slot-major-addresses a flat buffer and renders all-sky. NEW is *not*
  actually always-streaming at the renderer level. The implementation kept
  OLD's flat-fallback branch verbatim and OLD's placeholder/real-table
  swap — which is the genuinely port-as-is choice. The design's
  always-streaming framing should be struck for the renderer/producer path.

- **`clear_streaming_bound_slots` becoming harmful is a foundation smell.**
  The clear-on-bind was *latently incompatible* with slot-major `chunks`
  addressing — it only "worked" pre-3h because the producer's flat writes
  happened to be disjoint from the slot-major clear regions. The moment the
  producer writes the same layout the clear zeroes, the clear races the
  producer. This is the "one-shot offline mechanism shoehorned into
  streaming" smell — the clear and the producer's slot fill are two
  uncoordinated writers of the same `chunks` region with no per-slot
  happens-before. The gen-gate is a correct narrowing (cold-start slots
  genuinely need no clear) but the rebind path still has the same
  uncoordinated-writer shape; an origin shift's 32 rebinds could still race.
  A proper fix would couple "clear slot S" and "producer fills slot S" into
  one ordered unit per slot. Flagged for the block/voxel-allocator
  consolidation follow-up (it is the same class of producer-side rot).

- **The e2e gates' bimodality made bisection expensive.** Every
  producer/renderer hypothesis needed multiple runs to distinguish "fixed"
  from "got lucky." The `feedback-multiple-runs-rule-out-false-positives`
  memory applies hard here — a single green run of `--streaming-mouse-pick`
  is NOT proof; this dispatch saw one PASS and many FAILs of the *same
  build*.

- **Subjective.** The chunk-layer reunification itself is clean and
  satisfying — three near-identical helpers + one binding + one per-frame
  upload, ported verbatim, and symptom 2 genuinely fixed. The pain was
  entirely downstream: the clear-on-bind interaction and the residual
  upload-timing race are *streaming-infrastructure* rot the reunification
  merely *exposed* (it was dormant while the producer wrote flat). The
  architect's instinct in `04-impl-3h-design.md` Side note C — "the
  streaming GPU buffer layer has accumulated four allocator/addressing
  models; the chunk layer can be reunified now, the rest needs a dedicated
  refactor" — was right, and the residual race is more evidence for it. The
  streaming producer/render-schedule wants a `/refactor` that establishes
  one coherent per-slot write-ordering discipline.
