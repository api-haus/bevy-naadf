# Phase 3h — design: streaming GPU buffer address-scheme reunification

## delegate-architect design (2026-05-21)

> **Significant CG task — every `file:line` below was verified by Read/Grep
> against code at the worktree HEAD before citing.**

This design was produced after reading, in full: `04-impl-3h-context.md`,
`04-impl-3h-reuse-audit.md`, `04-impl-3g-write-render-diagnosis.md`, the OLD
`feat/streaming-world` slot-major WGSL + `window_indirection` wiring, and the
NEW `feat/streaming-v2` sites. It traces symptom 2, then designs the port-as-is
slot-major reunification — **but it also surfaces a foundation finding the
brief's reuse audit got wrong**, see `## Side notes`. Read the side-notes
section before treating the implementation plan as final; one of its calls is
load-bearing enough to need a user decision.

---

## 0. TL;DR for the orchestrator

- **Symptom 2 is traced** (§ 1). Mechanism: the renderer's camera is
  re-pinned to *window-local* coordinates every frame (`streaming/camera.rs`),
  but the renderer reads `chunks[]` with a *flat full-world* `flatten_index`.
  The producer also writes `chunks[]` flat-window-local. On a window shift the
  buffer content does **not** move with the window, but the renderer's read
  address does — so the world appears to translate. The address-scheme
  reunification (restoring `window_indirection` so the renderer reads
  `slot·4096 + chunk_in_seg` instead of a window-local flat index) **does**
  resolve symptom 2 — it is the same disease as symptom 1. No separate
  treatment needed beyond the reunification, *plus one camera-frame decision*
  (§ 1.4) the implementer must get right.
- **Symptom 1 reunification is designed** (§ 2-§ 6) — five sites, port-as-is
  from OLD's slot-major WGSL + `window_indirection` binding.
- **VRAM (§ 7): the port-as-is slot-major scheme does NOT change the buffer
  sizes and does NOT fix the budget violation.** The streaming window IS the
  full world (`WORLD_SIZE_IN_SEGMENTS = (16,2,16) = 512` segments = entire
  256·32·256 world). Slot-major with 512 slots allocates exactly the same
  bytes as flat-full-world. The ~1.5 GiB allocation is **untouched** by this
  phase. This is flagged as an open question, not silently worked around.
- **The reuse audit is wrong on one load-bearing point** (§ Side notes A):
  NEW's GPU producer (`chunk_calc.wgsl`) uses an **append-cursor + hash-map
  allocator** for blocks/voxels with the pointer baked into the chunk word;
  OLD's is **pure-spatial R26** (no cursor, no hash, no baked pointer). The
  audit's "only `chunk_idx` needs restoration; block/voxel writes are already
  slot-consistent" is false. The reunification as scoped by the audit makes
  `chunks` slot-major but leaves the producer's block/voxel allocator in a
  *third* incompatible model. This is the part that needs a user call.

---

## 1. Symptom 2 trace — "every reposition the world moves forward"

Staged, code-grounded. Symptom 2 is the *steady-state, zero-edit* failure;
symptom 1 is the *edit-path* failure. They share one root (no
`window_indirection` indirection), but symptom 2 is provable without any edit.

### 1.1 The renderer camera is window-local

`streaming/camera.rs::track_and_pin_camera` (`camera.rs:137-182`) runs every
`Update`. Step 3 (`camera.rs:177-181`):

```rust
let new_local = abs_pos.window_local(origin);
transform.translation = new_local;
```

`window_local` (`camera.rs:100-104`) is `to_world() - origin*SEGMENT_VOXELS`.
So the `Camera3d` `Transform.translation` the renderer consumes is **the
camera's position expressed in window-local voxel coordinates** — origin
subtracted off. `WindowedSlotMap`'s own module doc states this as the design
contract (`windowed_slot_map.rs:49-53`): *"the renderer ASSUMES that geometric
mapping (since the camera is pre-translated to window-local frame in
`pin_streaming_window_camera`)"*.

### 1.2 The renderer's `chunk_pos` is therefore window-local

The camera Transform feeds `GpuCamera.cam_pos_int` / `cam_pos_frac`
(`naadf_first_hit.wgsl:105-106`). `shoot_ray` walks from that origin
(`naadf_first_hit.wgsl:154-167`, `ray_tracing.wgsl:216,254-255`):

```wgsl
let cell_f = floor(mask * (sign(ray_dir)*0.5) + cur_pos) + vec3<f32>(ray_origin_int);
let cur_cell = vec3<i32>(cell_f);
...
let chunk_pos = vec3<u32>(cur_cell) / 16u;          // ray_tracing.wgsl:274
```

`cur_cell` is in the camera's frame = **window-local voxel space**. So
`chunk_pos` is a **window-local chunk position** (range `[0, 256)` per axis
when the window covers `[0, 256)` chunks).

### 1.3 But the renderer indexes `chunks[]` flat full-world — the break

`ray_tracing.wgsl:280-285` (NEW, post-3d):

```wgsl
let chunk_idx = flatten_index(
    chunk_pos,
    world_meta.size_in_chunks.x,                    // = 256
    world_meta.size_in_chunks.x * world_meta.size_in_chunks.y,
);
let chunk_texel = chunks[chunk_idx];
```

`world_data.wgsl:136-145` (NEW) confirms Phase 3d deleted the
`window_indirection` binding and the `streaming_chunk_index` helper; the
renderer reads at the plain flat index.

The producer side: `chunk_calc.wgsl:455-458` writes
`chunks[chunk_pos.x + chunk_pos.y·256 + chunk_pos.z·256·32]` where
`chunk_pos = group_id + params.chunk_offset` and `chunk_offset =
group_offset_in_chunks` is **window-local** (`producer.rs:226-233,285`:
`local = world_seg - origin`, `× segment_chunks`).

So at the **boot frame** (origin near world-centre) producer and renderer are
*coincidentally consistent*: both address `chunks[]` by the *same window-local
flat index*. A boot screenshot looks fine. The bug appears **on a window
shift**.

### 1.4 The window shift — why the world translates

`WindowedSlotMap::set_origin` (`windowed_slot_map.rs:362-445`) shifts the
window. Under the *current* (flat-window-local) scheme, after a shift by `+1`
segment in X:

1. A world segment `W` that was resident at window-local position `L` is now
   at window-local position `L - 1` (origin advanced; `local = W - origin`).
2. The producer does **not rewrite** `W`'s already-resident `chunks` content
   — `set_origin` is documented as a no-GPU-memcpy operation
   (`windowed_slot_map.rs:60-62`: *"`set_origin` shifts keep existing slots in
   place ... with no GPU memcpy"*). `W`'s chunk content stays physically at
   buffer offset `flatten((L)·16, …)` — where the producer first wrote it.
3. The renderer, after the shift, computes `chunk_pos` from a window-local
   camera that is now `1` segment further along. For the *same world content*
   `W`, the renderer's `chunk_pos` is now `(L-1)·16 + …`, so it reads
   `chunks[flatten((L-1)·16, …)]` — a **different buffer offset** than where
   `W`'s content lives.
4. Net effect: the buffer content is fixed in *buffer space*, but the renderer
   re-addresses it one segment over each shift. The resident terrain visually
   slides by exactly one segment per origin advance — *"every reposition the
   world moves forward."* The direction (forward) is the sign of the
   origin-shift relative to camera motion.

This is **the absence of the indirection layer**, expressed at steady state.
The `window_indirection` table exists precisely to break the rigid coupling
between *window-local geometry* and *buffer offset*: with it, the renderer
looks up `window_indirection[pack(seg_local)] → slot`, and the slot is a
**stable pool ID** that does not move when the origin shifts — `set_origin`
only rebuilds the indirection table (`windowed_slot_map.rs:414-428`), it never
moves slot content. The renderer then reads `chunks[slot·4096 + chunk_in_seg]`
and `W`'s content is found wherever its slot physically is.

### 1.5 Verdict — does the reunification resolve symptom 2?

**Yes — symptom 2 is resolved by the same `window_indirection` restoration
that resolves symptom 1, with one extra correctness obligation:**

The renderer-side `streaming_chunk_index` (OLD `world_data.wgsl:166-200`) takes
`chunk_pos` and does `seg_local = chunk_pos / 16`, then
`window_indirection[pack(seg_local)]`. For `pack` to land inside the
512-entry table, **`seg_local` must be window-local** (`[0, 16)`×`[0, 2)`×
`[0, 16)`). The renderer's `chunk_pos` IS window-local (§ 1.2) — so the
renderer feeds a window-local `chunk_pos`, `seg_local` is window-local, `pack`
is in-range, and the lookup resolves. **This is correct as-is in OLD and
correct under the port** — provided `track_and_pin_camera` keeps re-pinning the
camera to window-local (it does; do not touch it).

**The one obligation:** the *indirection table the GPU reads* must be the table
for *this frame's origin*. `set_origin` runs in the main world; the GPU upload
must happen after `set_origin` and before the renderer's dispatch, every
frame. OLD did this via `upload_window_indirection` in `Render::Queue`
(`mod.rs:3270` comment). The NEW port must replicate that ordering (§ 5.3).
If the uploaded table lags the camera by one frame, symptom 2 returns as a
one-frame jitter on every shift. **This is the subtle failure mode the
implementer must verify** — see § 8 verification.

> Note: § 1.4 is the *renderer-vs-producer* disagreement. The 3g diagnosis
> § 3.2 framed the producer as "internally split" (chunk writes window-local
> flat, bounds dispatches slot-major). Both are the same root: no indirection.
> Restoring the indirection makes the producer's chunk writes slot-major too
> (§ 4), which closes the § 3.2 split. See § 4.3 for why it self-resolves.

---

## 2. The reunification — target scheme & scope

**Target scheme: slot-major R26, end-to-end, port-as-is from OLD.** Every
`chunks` access becomes `streaming_chunk_index*(chunk_pos) → slot·4096 +
chunk_in_seg_idx`, resolved through a GPU-resident `window_indirection` table
uploaded per frame from `WindowedSlotMap::indirection_buffer()`.

The five sites (3g § 5) + the GPU `window_indirection` binding/upload + the
`cpu_and_wgsl_chunk_index_agree` test rewrite + the `lib.rs` SSoT comment.

**Always-streaming simplification (faithful, per the brief):** OLD's
`streaming_chunk_index*` opens with `if (arrayLength(&window_indirection) <= 1u)
{ return <flat fallback>; }` — the non-streaming dual-mode branch. NEW is
always-streaming. The port **keeps the helper body's streaming path verbatim**
and **drops the `arrayLength <= 1u` flat-fallback branch** (the placeholder
binding is never used in NEW; the table is always the real 512-entry one).
This is the documented faithful simplification — not a divergence.

**OLD `file:line` restoration targets (verified):**

| OLD shader | helper | OLD `file:line` |
|---|---|---|
| `chunk_calc.wgsl` | `streaming_chunk_index_cc` + binding 8 decl | `streaming-world/.../chunk_calc.wgsl:137-168` |
| `world_change.wgsl` | `streaming_chunk_index_wc` + `streaming_chunk_load_wc` + binding 8 | `streaming-world/.../world_change.wgsl:137-177` |
| `world_data.wgsl` | `streaming_chunk_index` + `streaming_chunk_load` + binding 8 | `streaming-world/.../world_data.wgsl:154-236` |
| GPU buffer + upload | `window_indirection_buffer` alloc + per-frame `write_buffer` | `streaming-world/.../render/construction/mod.rs:1835-1869, 3252-3271` |

The slot-major formula is byte-identical across all three OLD WGSL files:
`pack = seg_local.x + seg_local.y·16 + seg_local.z·32`, `slot =
window_indirection[pack]`, `return slot·4096 + chunk_in_seg_idx`. The pack
hardcodes the `(16,2,16)` window — correct for NEW's streaming preset
(`world_size.rs:16`).

---

## 3. Site WRITE — CPU edit path (`streaming/chunk_index.rs`)

**No change to the resolver function.** `streaming_chunk_index`
(`chunk_index.rs:51-105`) is already correct slot-major
(`slot·CHUNKS_PER_SLOT + chunk_in_seg_idx`, line 104). The audit confirms it
and the 3g diagnosis confirms it. The WRITE path
(`world/data.rs:888-902,950-952,1035`) emits slot-major chunk/block/voxel
pointers — also already correct.

**Change required — the doc comment + the test (§ 6).** `chunk_index.rs:1-13`
claims this module *"Mirrors `world_change.wgsl:143-169` 1:1"* — true again
*after* the port (currently false; 3g § 3.1). After § 4.2 lands, this comment
becomes accurate; update the line range it cites to the new
`world_change.wgsl` helper location.

---

## 4. Site PRODUCER + APPLY — restore `streaming_chunk_index*` in the 3 WGSL files

### 4.1 `chunk_calc.wgsl` — restore `streaming_chunk_index_cc`

- **Restore binding:** `@group(0) @binding(8) var<storage, read>
  window_indirection: array<u32>;` — port from OLD `chunk_calc.wgsl:137-138`
  into NEW `chunk_calc.wgsl` after line 140 (after the `hash_coefficients`
  binding-7 decl). Replaces the Phase-3d comment block at NEW
  `chunk_calc.wgsl:142-146`.
- **Restore helper:** port `streaming_chunk_index_cc` from OLD
  `chunk_calc.wgsl:142-168`, **dropping** the `arrayLength <= 1u` branch
  (lines 143-147) — keep only the streaming body (lines 148-167).
- **Rewire the chunk write:** NEW `chunk_calc.wgsl:455-458` currently inlines
  the flat formula. Replace with
  `let chunk_idx = streaming_chunk_index_cc(chunk_pos);` then
  `if (chunk_idx != 0xFFFFFFFFu) { chunks[chunk_idx] = vec2<u32>(state, 0u); }`.
  OLD `chunk_calc.wgsl:460,478-480` is the verbatim shape.

> **`chunk_pos` is window-local on the producer side.** `chunk_pos = group_id +
> params.chunk_offset` with `chunk_offset = group_offset_in_chunks`
> (`producer.rs:285`), which is window-local. `streaming_chunk_index_cc` then
> does `seg_local = chunk_pos/16` (window-local), `pack`, lookup — exactly the
> same window-local→slot translation the renderer does. Producer and renderer
> now resolve the *same* `chunk_idx` for the same world content. **This closes
> the 3g § 3.2 producer-vs-renderer split** (§ 4.3).

### 4.2 `world_change.wgsl` — restore `streaming_chunk_index_wc`

- **Restore binding 8** (`window_indirection`), porting from OLD
  `world_change.wgsl:137-138`, replacing the NEW Phase-3d comment at
  `world_change.wgsl:131-138`.
- **Replace the flat helper:** NEW `world_change.wgsl:144-148`
  (`streaming_chunk_index_wc`, flat) → port OLD `world_change.wgsl:143-168`
  streaming body (drop the `arrayLength <= 1u` branch). NEW's
  `streaming_chunk_load_wc` (`world_change.wgsl:153-155`) → port OLD's
  `streaming_chunk_load_wc` (`world_change.wgsl:171-177`) which adds the
  `idx == 0xFFFFFFFFu → return vec2(0,0)` page-fault guard.
- **Call sites:** `apply_group_change` (`world_change.wgsl:362-363`) and
  `apply_chunk_change` (`world_change.wgsl:496-498`) call
  `streaming_chunk_index_wc` / `streaming_chunk_load_wc` — **no call-site
  edits**, the helper signature is unchanged. They DO need the EMPTY_SLOT
  guard restored: wrap the `chunks[chunk_idx] = …` writes in
  `if (chunk_idx != 0xFFFFFFFFu)` (NEW dropped the guard in the Phase-3d
  comment at lines 421-424, 493-495). OLD did not need this for
  `apply_group_change` because the always-resident assumption held; under NEW
  the guard is cheap insurance — port OLD's behaviour where it has it.
- **`apply_block_change` / `apply_voxel_change` — NO formula change.** They
  consume the CPU-supplied `change_pointer` directly
  (`world_change.wgsl:519,571`). The `change_pointer` is the slot-major
  pointer the CPU WRITE path emits (§ 3). Audit borderline call confirmed.

### 4.3 The 3g § 3.2 producer split — resolves under the port (not separate)

3g § 3.2 listed three producer inconsistencies. After § 4.1:

1. **`chunks[]` flat-window-local → slot-major.** Fixed by § 4.1 — chunk
   writes now go through `streaming_chunk_index_cc`.
2. **bounds dispatches slot-major (`dispatch_offset = slot·4096`).** Already
   slot-major (`producer.rs:267,362`) — now *consistent* with (1) instead of
   ahead of it. No change needed.
3. **block/voxel content append-allocated.** **NOT resolved by § 4.1.** See
   § Side notes A — this is the part the audit missed. The append-cursor
   allocator in NEW's `calc_block_from_raw_data` is a third addressing model
   and the port-as-is of OLD's `streaming_chunk_index_cc` does not touch it.

So § 3.2 *partially* self-resolves: the `chunks`-layer split closes; the
block/voxel allocator split does **not**, and is a live open question (§ 7.2,
§ Side notes A).

---

## 5. Site RENDER + the `window_indirection` GPU binding/upload

### 5.1 `world_data.wgsl` — restore `streaming_chunk_index` + binding 8

- **Restore binding:** `@group(0) @binding(8) var<storage, read>
  window_indirection: array<u32>;` — port OLD `world_data.wgsl:154`,
  replacing the NEW Phase-3d comment at `world_data.wgsl:136-145`. In NEW the
  renderer `@group(0)` already has bindings 0-7 (`entity_instances_history` is
  binding 7, `world_data.wgsl:134`), so `window_indirection` is **binding 8** —
  same slot OLD used.
- **Restore helpers:** port OLD `streaming_chunk_index` +
  `streaming_chunk_load` (`world_data.wgsl:166-236`), dropping the
  `world_meta.streaming_active == 0u` branch (`world_data.wgsl:167-171`) —
  NEW removed `streaming_active` from `GpuWorldMeta` (`world_data.wgsl:34`
  comment); the field slot is `_pad0`. Keep only the streaming body
  (`world_data.wgsl:176-200`) for `streaming_chunk_index`, and the full
  `streaming_chunk_load` (`world_data.wgsl:230-236`) which returns
  `vec2(0,0)` on `0xFFFFFFFFu`.
- **Rewire `ray_tracing.wgsl`:** NEW `ray_tracing.wgsl:280-285` inlines the
  flat `flatten_index`. Replace with
  `let chunk_idx = streaming_chunk_index(chunk_pos);` +
  `let chunk_texel = streaming_chunk_load(chunk_pos);`. OLD
  `ray_tracing.wgsl:307-308` is the verbatim shape. `ray_tracing.wgsl` imports
  the helpers via `#import "shaders/world_data.wgsl"::{...}` — add
  `streaming_chunk_index, streaming_chunk_load, window_indirection` to the
  import list (OLD `ray_tracing.wgsl:34` shows the import shape).

> **Block/voxel descent:** NEW `ray_tracing.wgsl:311-324` follows the
> *pointer baked in the chunk word* (`cur_node & 0x3FFFFFFF`). OLD's renderer
> derived block/voxel addresses *purely spatially*
> (`block_index = chunk_idx · BLOCKS_PER_CHUNK + block_pos_flat`). **These are
> different descent models.** The port-as-is of `streaming_chunk_index` fixes
> only the *chunk-layer* read. Whether the renderer's block/voxel descent
> stays pointer-following (NEW) or becomes spatial (OLD) depends on the
> producer-side decision in § 7.2 / § Side notes A. **For the edit path the
> pointer-following model is self-consistent** (the CPU WRITE path bakes a
> slot-major-derived R26-spatial pointer into the new chunk word, and the
> renderer follows it). **For the producer terrain it is NOT** — the producer
> bakes an append-cursor pointer. See § Side notes A.

### 5.2 The 8 `// slot 8 gone` Rust binding-descriptor sites

Verified at NEW HEAD (the audit's list, re-confirmed):

| site | NEW `file:line` | restore |
|---|---|---|
| renderer `world_layout` descriptor | `render/pipelines.rs:442` | add a 9th entry: `storage_buffer_read_only_sized(false, None)` for `window_indirection` |
| renderer world bind group (placeholder path) | `render/prepare/world.rs:548-561` | add the indirection buffer as the 9th `BindGroupEntries::sequential` entry |
| renderer world bind group (entities path) | `render/prepare/world.rs:621` | same — add 9th entry to `rebuild_world_bind_group_with_entities` |
| construction `world_layout` descriptor | `render/construction/chunk_calc.rs:95` | add a 9th binding to `construction_world_layout_descriptor()` |
| construction world bind group | `render/construction/mod.rs:1601-1603` | add the indirection buffer as the 9th sequential entry |
| `render/prepare/world.rs:145` | `prepare/world.rs:145` | this is a layout-shape comment near the renderer world bind group — restore alongside the bind group |

> The audit listed `render/construction/mod.rs:1602` and a `world_change.wgsl`
> comment site. `mod.rs:1602` is the comment inside the bind-group at
> `mod.rs:1595-1604` — same site as the construction world bind group above.
> The `world_change.wgsl`/`chunk_calc.wgsl` comment lines are the WGSL-side
> restorations in § 4. Total Rust sites: 5 distinct (renderer layout + 2
> renderer bind groups + construction layout + construction bind group).
> The `world_change.wgsl` group(0) is **shared** with `chunk_calc.wgsl` via
> `chunk_calc::construction_world_layout_descriptor()` (NEW
> `world_change.wgsl:91-94` documents the share) — so restoring the
> construction layout once covers both W1 and W2.

### 5.3 The `window_indirection` GPU buffer + per-frame upload

- **Allocate** a `BufferUsages::STORAGE | COPY_DST` buffer of `512 · 4 = 2048`
  bytes, init to `EMPTY_SLOT` (`0xFFFFFFFF`). Port from OLD `mod.rs:1841-1861`.
  NEW already has the CPU data: `streaming_extract.window_indirection`
  (`producer.rs:197` passes `&streaming_extract.window_indirection`).
- **Upload per frame** from `WindowedSlotMap::indirection_buffer()`
  (`windowed_slot_map.rs:189`) via `RenderQueue::write_buffer`. OLD ran this in
  `Render::Queue` (`mod.rs:3270` comment: *"`upload_window_indirection` in
  Render::Queue (before this dispatch fires)"*).
- **Ordering obligation (§ 1.5):** the upload must run *after* the main-world
  `set_origin` extract and *before* both the producer dispatch and the
  renderer dispatch. The extract already happens (`streaming_extract` is
  populated in the extract schedule); the upload is a `write_buffer` in
  `Render::Queue` consuming `streaming_extract.window_indirection`. The
  `EncoderResource` ordering: producer (`producer.rs`) and renderer both bind
  the same `window_indirection_buffer`; the `write_buffer` is scheduled before
  the frame's `submit`, so both passes see this frame's table. **Verify the
  upload is not gated behind a build-once flag** (OLD's was per-frame; the NEW
  port must be per-frame too — a build-once upload reintroduces symptom 2).

> **No new data plumbing.** The CPU indirection table is already extracted to
> the render world (`producer.rs:197`). The only new code is the GPU buffer +
> the per-frame `write_buffer` + the 5 binding-descriptor edits.

---

## 6. The `cpu_and_wgsl_chunk_index_agree` test rewrite + the SSoT comment

### 6.1 The test (`chunk_index.rs:159-233`) — currently a ghost-pinning test

3g § 6.1 + the audit confirm: `cpu_and_wgsl_chunk_index_agree` re-implements
the WGSL formula *inline* (`chunk_index.rs:186-207`). It passes CPU-against-CPU
because the inline "WGSL" re-impl is the same formula as the CPU code. It
gave false confidence through 3d/3e/3f.

**Rewrite — pin against the real shader text.** The test must read the actual
`world_change.wgsl` source and verify the formula, not re-implement it. Two
viable mechanisms (implementer picks; recommendation: option (a)):

- **(a) Parse-the-real-shader assertion.** At test time, `include_str!` the
  `world_change.wgsl` source, locate the `streaming_chunk_index_wc` body, and
  assert it contains the exact slot-major lines the CPU mirror depends on
  (`slot * 4096u + chunk_in_seg_idx`, `seg_local.x + seg_local.y * 16u +
  seg_local.z * (16u * 2u)`). This is a *drift detector* — if a future phase
  edits the WGSL formula, the substring assertion fails. Precedent exists:
  `render::construction::shader_drift_guard::bounds_common_inline_matches_ref`
  (`chunk_calc.wgsl:44-46` references it) already pins inline-vs-reference WGSL
  by reading the real shader text. Mirror that pattern.
- **(b) Generated-constant SSoT.** Hoist the magic numbers (`4096`, the pack
  strides `16`, `32`) into shared `const`s and have both the WGSL (via a
  `#{...}` shader-def) and the Rust read them. Heavier; out of port-as-is
  scope. Note it as a follow-up, do not do it this phase.

The test must also cover the **symptom-2-relevant property**: bind segments at
*non-zero window origin*, shift the origin, and assert the CPU resolver +
indirection table still agree after the shift. The current test
(`chunk_index.rs:170-233`) binds at origin 0 only — it would not have caught
symptom 2. Add a `set_origin`-then-resolve case.

### 6.2 The `lib.rs:131-149` SSoT comment

3g § 6.4: the comment claims the GPU buffers are slot-major and the WGSL
`streaming_chunk_index*` family consumes the constants slot-major. Post-3d that
was false. **After this phase it is true again** — so the comment becomes
accurate. The only edit: it currently cites the WGSL helpers as the consumers;
re-verify the cited line ranges match the restored helpers' new locations and
update them. Also strike any "(lands in 3b/3d)" future-tense framing — the
machinery now exists.

### 6.3 The gate-timing note (3g § 6.2) — corrective, in-scope

3g § 6.2: `--streaming-mouse-pick` fires the pick at f≈130 mid-cold-start;
the before/after captures straddle terrain convergence. The brief permits a
gate-timing correction *in the same phase* if it materially cleans the
measurement. After the reunification the cube *will* render, so the rect-Δ
should clear 8.00 cleanly — but if the cold-start straddle still inflates the
full-frame Δ noise, move the pick to fire post-cold-start (after
`unfulfilled` reaches 0, ~f300). **Do not lower the 8.00 floor.** This is a
measurement-window correction, not a signal weakening. It is optional —
land it only if the rect-Δ is marginal after the address fix.

---

## 7. VRAM quantification against the ~1 GB budget

### 7.1 The numbers — and why slot-major does not help here

The streaming window covers the **entire world**:
`WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)` (`world_size.rs:16`) = 512 segments,
and `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)` (`world_size.rs:36`,
test-pinned at `world_size.rs:52`). 512 segments × `CHUNKS_PER_SLOT = 4096` =
2,097,152 chunks = exactly the full-world chunk count.

`WindowedSlotMap` capacity = `16·2·16 = 512` slots (`residency.rs:137-143`,
`windowed_slot_map.rs:124`). **Number of physical slots = number of world
segments.** Slot-major addressing therefore allocates buffers sized to *all
512 slots* = the *whole world*. Slot-major buys an **indirection** (content
stays addressable across origin shifts), **not a VRAM reduction** — there is
no residency window smaller than the world to cap against.

Formula and bytes, slot-major, 512 slots:

| buffer | formula | u32 count | bytes | MiB |
|---|---|---|---|---|
| `chunks` | `512 · 4096 · 2` (vec2) | 4,194,304 | 16,777,216 | **16 MiB** |
| `blocks` | `512 · 4096 · BLOCKS_PER_CHUNK(64)` | 134,217,728 | 536,870,912 | **512 MiB** |
| `voxels` (NEW `VOXEL_U32S_PER_CHUNK_BUDGETED=2048`) | `512 · 4096 · 2048` | 4,294,967,296 | 17,179,869,184 | **16 GiB** |
| `voxels` (OLD `VOXEL_U32S_PER_CHUNK_BUDGETED=64`) | `512 · 4096 · 64` | 134,217,728 | 536,870,912 | **512 MiB** |

The current NEW flat-full-world allocation (`prepare/world.rs:311-345`):
`blocks = chunk_count·64 = 512 MiB`, `voxels = chunk_count·128 = 1 GiB`. (NEW's
flat path sizes `voxels` at `chunk_count·128`, an empirical 16× sparsity
factor on the `chunk_count·2048` worst case — `prepare/world.rs:319-321`.)

### 7.2 The budget verdict — **OPEN QUESTION, flagged for the user**

- **`chunks` (16 MiB):** within budget. Slot-major == flat here. ✅
- **`blocks` (512 MiB):** over half the ~1 GB total budget on its own, but the
  same under slot-major or flat. The reunification does not change it. ⚠️
- **`voxels`:** this is the live decision.
  - If the port restores OLD's `VOXEL_U32S_PER_CHUNK_BUDGETED = 64`, the
    *worst-case* slot-major `voxels` is **512 MiB**. `chunks + blocks +
    voxels = 16 + 512 + 512 = 1040 MiB` — marginally over ~1 GB before any
    other allocation (`segment_voxel_buffer`, hash_map, bound queues, TAA
    ring, GI buffers). **Still a budget violation, smaller than today.**
  - If the port keeps NEW's `VOXEL_U32S_PER_CHUNK_BUDGETED = 2048`, the
    slot-major *worst case* is **16 GiB** — catastrophically over. NEW's flat
    path dodges this only via the `chunk_count·128` 16× sparsity heuristic
    (`prepare/world.rs:344`); a *true* slot-major allocation cannot apply that
    heuristic because every slot must be addressable at its full
    `4096·2048` stride.

**This phase cannot silently pick a workaround. The user must decide:**

1. **Port-as-is including OLD's `VOXEL_U32S_PER_CHUNK_BUDGETED = 64`** (2
   mixed blocks per chunk, R26 Option E budget). This makes the whole scheme
   *internally coherent* with OLD's pure-spatial producer — but it is a
   **rendering-fidelity reduction** (chunks with >2 mixed blocks degrade
   excess blocks to UNIFORM_EMPTY, OLD `chunk_calc.wgsl:446-454`). And it
   *still* lands at ~1040 MiB worst case — a residual budget violation.
2. **Keep `2048` and accept that the slot-major `voxels` buffer cannot be
   fully allocated** — i.e. keep a sparsity-capped allocation. But slot-major
   spatial addressing is *incompatible* with a sparsity-capped buffer: a
   spatial address `slot·4096·2048 + …` can land anywhere in the 16 GiB
   range. You cannot have both "every chunk's voxels at a fixed spatial
   offset" and "buffer smaller than the sum of those offsets."
3. **Keep NEW's append-cursor allocator for blocks/voxels** (the 16×-sparsity
   `chunk_count·128` allocation works *because* the cursor packs densely) and
   make *only `chunks` slot-major*. This resolves symptoms 1 & 2 (both are
   chunk-layer addressing bugs) at the current VRAM, but leaves the
   block/voxel layer on a non-spatial allocator — see § Side notes A for why
   that is actually *coherent for the chunk-pointer-following renderer* and
   may be the right answer.

**Architect's recommendation (a recommendation, not a decision):** option 3.
Symptoms 1 and 2 are both *chunk-layer* addressing failures (the renderer
reads the wrong `chunks[]` slot; everything below the chunk word is reached by
a pointer *stored in* that word). Restoring slot-major *only for the `chunks`
buffer* — keeping NEW's append-cursor block/voxel allocator and the renderer's
pointer-following descent — fixes both symptoms, stays within the current
VRAM envelope, and does not require the OLD `=64` fidelity reduction. It is a
*smaller* port than the full OLD R26 restoration, and it is the port that
matches NEW's actual producer/renderer. **But it is a divergence from
"port-as-is the full OLD slot-major scheme"** — which is why it needs explicit
user authorization per project `CLAUDE.md` "Port-as-is discipline." See
§ Side notes A for the full argument; this is the single most important thing
in this document for the orchestrator to surface to the user.

---

## 8. Verification surface for the downstream impl phase

Per project `CLAUDE.md` "Verification discipline" — never smoke
`bevy-naadf`. The downstream impl must:

- `cargo build --workspace` — compiles.
- `cargo test --workspace --lib` — the rewritten
  `cpu_and_wgsl_chunk_index_agree` must pass *and* now exercise the
  `set_origin` shift case (§ 6.1). All 271 existing tests stay green.
- `cargo run --bin e2e_render -- baseline` — unchanged PASS.
- `cargo run --bin e2e_render -- --streaming-mouse-pick` ×3 — must go to FULL
  PASS (framebuffer rect-Δ ≥ 8.00) deterministically. This is the symptom-1
  gate.
- **Symptom 2 needs a gate.** No existing e2e gate exercises a *window shift
  then re-render*. Per `CLAUDE.md` ("If a runtime behavior needs programmatic
  proof and no e2e gate covers it, add a gate to `e2e_render`"), the impl
  phase should **add a gate**: walk the camera far enough to force ≥1
  `set_origin` shift, capture a framebuffer of a fixed-world landmark before
  and after, and assert the landmark renders at the **same screen region**
  (within a tolerance) — i.e. the world did not translate. Without this gate
  symptom 2's fix is unverifiable except by the user's live check. The
  `streaming_window.rs` / `farlands_walkback.rs` e2e harnesses already drive
  camera walkback and `set_origin`; the new gate can reuse that driver.
- User live-visual gate: streaming preset walkback + edit (cube renders, world
  stays fixed across repositions).

---

## Decisions & rejected alternatives

1. **Slot-major for the `chunks` buffer — chosen.** Rejected: flat-world (3g
   showed it is what NEW *mostly* is, but it has no indirection so the world
   translates on every shift — symptom 2 is unfixable under flat); window-local
   flat (same problem, content rigidly coupled to window geometry). Slot-major
   is the only scheme where slot IDs are stable across origin shifts.
   *Flips if:* the streaming window were ever made smaller than the world AND
   a different indirection (e.g. a virtual-address scheme) were chosen — not
   in scope.
2. **Block/voxel layer — recommend keeping NEW's append-cursor allocator
   (option 3, § 7.2), NOT restoring OLD's pure-spatial R26.** Rejected: OLD's
   full R26 restoration. Reason: OLD's R26 needs `VOXEL_U32S_PER_CHUNK_BUDGETED
   = 64`, which (a) is a rendering-fidelity reduction (>2 mixed blocks/chunk
   degrade), (b) still violates the ~1 GB budget at ~1040 MiB, (c) requires
   replacing NEW's *renderer* block/voxel descent (pointer-following) with
   OLD's (spatial) — a much larger port than the brief scoped. Keeping the
   append-cursor allocator fixes both symptoms (they are chunk-layer bugs) at
   the current VRAM with a smaller, NEW-coherent change. *Flips if:* the user
   wants the full OLD R26 fidelity/streaming-eviction model and accepts the
   `=64` fidelity cut + the residual budget violation — that is a legitimate
   call, but it must be the *user's*, made with eyes open. **This is the
   load-bearing decision; it is surfaced as an open question, not silently
   taken.**
3. **Always-streaming simplification = drop the `arrayLength <= 1u` flat
   branch.** Chosen per the brief's explicit authorization. Rejected: keeping
   the dual-mode branch dead-but-present (extra surface, drift risk; NEW has
   no non-streaming preset that reaches these shaders). *Flips if:* a
   non-streaming preset is ever re-introduced through the construction/render
   path — not planned.
4. **`cpu_and_wgsl_chunk_index_agree` rewrite = parse-the-real-shader (option
   a).** Rejected: generated-constant SSoT (option b — heavier, out of
   port-as-is scope; noted as a follow-up). Rejected: leaving the inline
   re-impl (it is the exact failure mode that masked the bug through 3
   phases). Precedent: `shader_drift_guard::bounds_common_inline_matches_ref`
   already reads real WGSL text.
5. **Add a symptom-2 e2e gate** rather than rely on the user's live check.
   Per `CLAUDE.md` verification discipline + the `feedback-primitives-then-
   analytical-invariants` memory ("system must self-report unfulfilled state
   analytically, not via screenshots"). *Flips if:* the orchestrator decides
   the existing `streaming_window` gate already covers a post-shift re-render
   assertion — it does not today (verified: it drives `set_origin` but does
   not assert landmark screen-stability), so the gate is genuinely new.
6. **Renderer `window_indirection` = binding 8.** NEW's renderer `@group(0)`
   has bindings 0-7 (entity track ends at 7, `world_data.wgsl:134`); 8 is the
   next free slot — same number OLD used. No renumbering of existing bindings.

## Assumptions made

- **The streaming window equals the full world for the foreseeable life of
  this branch.** `WORLD_SIZE_IN_SEGMENTS = (16,2,16)` and the residency window
  is built from exactly that (`residency.rs:137-143`). If a future phase
  introduces a *sub-world* streaming window, the VRAM math in § 7 changes
  entirely (slot-major would then genuinely cap VRAM). This design's VRAM
  verdict is correct *only* under window == world.
- **`track_and_pin_camera` keeps the renderer camera window-local.** Symptom
  2's fix (§ 1.5) depends on the renderer feeding a window-local `chunk_pos`
  so `pack(seg_local)` lands in the 512-entry table. If a future change makes
  the renderer camera world-absolute, `streaming_chunk_index`'s `seg_local =
  chunk_pos/16` would index out of the 512-entry table. The design assumes the
  camera pin is untouched.
- **The `window_indirection` upload can be scheduled in `Render::Queue` after
  the streaming extract.** OLD did exactly this (`mod.rs:3270` comment).
  Assumed NEW's render schedule still has a `Queue`-phase slot before the
  producer + renderer dispatches where a `write_buffer` consuming
  `streaming_extract.window_indirection` can run. If NEW's schedule moved the
  extract after the dispatch, this needs a schedule edit — the impl phase must
  verify the ordering.
- **`apply_block_change` / `apply_voxel_change` need no change.** Assumed the
  CPU WRITE path's slot-major `change_pointer` (§ 3) is correct under the
  *append-cursor* block/voxel allocator decision (option 3). Under option 3 the
  edit path bakes a slot-major-derived R26-spatial block pointer into the new
  chunk word and the renderer follows it — self-consistent *for edits*. This
  assumption holds for option 3; under option 1 (full R26) it also holds. It
  would need re-examination only under a scheme not considered here.
- **`construction_world_layout` is shared by W1 (`chunk_calc.wgsl`) and W2
  (`world_change.wgsl`).** NEW `world_change.wgsl:91-94` documents the share.
  Assumed restoring the layout's binding 8 once covers both shaders' bind
  groups. If W2 has a *separate* layout in NEW, two layout edits are needed —
  the impl phase must verify.
- **The 271-test baseline is current.** Taken from 3g § 1; if HEAD moved since
  3g, re-baseline.

## Side notes / observations / complaints

**A. The reuse audit is wrong on a load-bearing point — and this is the most
important thing in this document.** The audit's candidate table (row "NEW —
GPU producer chunk writes") and its "Top reuse recommendation" state that
*"OLD block/voxel writes ... are already spatial-consistent with slot-major
`chunk_idx`; only the `chunk_idx` computation needs restoration."* That is true
of **OLD's** producer. It is **false of NEW's**. I read both:

- OLD `chunk_calc.wgsl::calc_block_from_raw_data` (`streaming-world/.../chunk_calc.wgsl:364-510`)
  is **pure-spatial R26**: no hash map, no `get_voxel_pointer`, no append
  cursor. It writes `blocks[chunk_idx·64 + local_index]` and
  `voxels[chunk_idx·64 + rank·32 + i]` — every address derived from
  `chunk_idx`. The hash-map binding is kept *"for layout compatibility but
  never read"* (OLD `chunk_calc.wgsl:346`).
- NEW `chunk_calc.wgsl::calc_block_from_raw_data` (`chunk_calc.wgsl:293-467`)
  is the **pre-R26 hash-map allocator**: `get_voxel_pointer` does
  open-addressing CAS dedup into `hash_map`, `voxels` are written at the
  hash-allocated `block_voxel_count[0]` cursor, `blocks` at the
  `insert_block_index = atomicAdd(&block_voxel_count[1], 64)` append cursor.
  The block pointer is **baked into the chunk word** (`state = new_base |
  (CHILD<<30)`, `chunk_calc.wgsl:445`).
- NEW's renderer (`ray_tracing.wgsl:311-324`) **follows that baked pointer**
  (`block_index = (cur_node & 0x3FFFFFFF) + flatten(block_pos)`). OLD's
  renderer (`streaming-world/.../ray_tracing.wgsl`, `block_index =
  chunk_idx·BLOCKS_PER_CHUNK + block_pos_flat`) derives it **spatially**.

So NEW and OLD have **different renderer descent models and different producer
allocator models for the block/voxel layer.** Restoring OLD's
`streaming_chunk_index_cc` into NEW's `chunk_calc.wgsl` makes the *chunk write*
slot-major — but the block/voxel writes are still append-cursor, and the
renderer still pointer-follows. The audit's "port-as-is, no new implementation
needed, everything was working in OLD, 3d deleted it, 3h restores it" is true
**for the chunk layer only.** A naive port that follows the audit verbatim
would leave the producer's block/voxel allocator as a *fourth* scheme and the
implementer would discover it mid-flight. I have designed around it (§ 7.2
option 3) but the orchestrator must not let the impl phase treat the audit's
five-step list as complete — it is complete for `chunks`, not for
`blocks`/`voxels`.

**B. The slot-major scheme provides zero VRAM benefit on this branch, and the
"mobile 256 MiB binding cap" rationale in the context bundle is therefore
unsupported by the current geometry.** The context bundle and 3g § 5 both
justify slot-major partly via "caps the buffers to the residency window" and
the mobile binding cap. But the residency window IS the whole world
(`WORLD_SIZE_IN_SEGMENTS = (16,2,16)`, § 7.1). Slot-major allocates the
*identical* bytes to flat-full-world. The mobile-256-MiB argument only bites if
the window is made smaller than the world — which is a *future* phase, not
this one. The honest framing: slot-major is restored here **to fix the
indirection (symptom 1 + 2), not to save VRAM.** The VRAM violation
(`blocks` 512 MiB, `voxels` 0.5–16 GiB) is orthogonal and survives this phase
untouched. The brief's instruction to "quantify whether it fits the ~1 GB
budget" has the answer: **it does not, and slot-major does not change that.**
This should be said plainly to the user — the streaming address fix and the
VRAM budget fix are two different problems and this phase only addresses the
first.

**C. Foundation-rot assessment — is iterating inside this architecture
viable?** Partly. The *chunk-layer* reunification (§ 4-§ 5) is clean,
well-bounded, port-as-is, and genuinely fixes both observed symptoms. That part
is worth doing and the architecture supports it. But the streaming GPU buffer
layer has now accumulated, by my count, **four** allocator/addressing models
layered across phases: (1) the pre-R26 hash-map append cursor still live in
NEW's producer; (2) the R26 pure-spatial scheme OLD shipped and NEW's CPU WRITE
path + `lib.rs` SSoT still assume; (3) the Phase-3d flat-window-local collapse;
(4) the slot-major indirection this phase restores. The 3g diagnosis called
this "rotten" and recommended a `/refactor`; I concur for the *block/voxel
allocator specifically*. The chunk layer can be reunified now; the block/voxel
allocator should be a **separate, explicitly-scoped phase** that picks ONE of
{append-cursor, pure-spatial R26} and deletes the other — not bolted onto this
phase. Doing it here would balloon the port past "port-as-is" into a redesign.
My recommendation: land the chunk-layer reunification (it closes the user's
two symptoms), and open a follow-up for the block/voxel allocator
consolidation + the VRAM budget — with the user's § 7.2 decision as that
phase's entry point.

**D. The brief is mildly over-constrained on "port-as-is the full slot-major
scheme."** The brief and context bundle treat "slot-major end-to-end,
port-as-is from OLD" as settled and not a design fork. For the *chunk layer*
that is correct and I followed it. But "end-to-end" silently includes the
block/voxel layer, and there port-as-is collides with (a) NEW's different
producer, (b) NEW's different renderer descent, (c) the VRAM budget, (d) a
fidelity reduction. The brief's own escape hatch — "if the port reveals OLD's
solution genuinely cannot be ported as-is ... bail out and say so loudly" — is
the right instruction and I am invoking it here: **the full OLD slot-major
scheme cannot be ported as-is to NEW's block/voxel layer without either a
fidelity cut + residual budget violation (option 1) or replacing NEW's
renderer descent (a redesign).** The chunk layer ports cleanly; the block/voxel
layer does not. I have not invented a fresh scheme — option 3 is "keep what
NEW already has for blocks/voxels, port OLD's `chunks` indirection" — the
minimal change. But the orchestrator should present § 7.2 to the user as a
real fork, because the brief's "not a design fork" framing only holds for the
chunk layer.

**E. `streaming_chunk_index_from_indirection` (`chunk_index.rs:121-157`) is a
second CPU resolver** kept for snapshot-based decoders
(`e2e::streaming_aadf_parity`). The snapshot framework was deleted (3g § 3.3).
Check whether this function still has a live caller; if not, it is dead code
that should be deleted in the same phase (it duplicates the slot-major formula
a third time — exactly the SSoT-divergence smell). Not load-bearing for the
reunification; flagged as cleanup.

**F. Subjective.** The chunk-layer fix is satisfying and small — restoring one
binding + three near-identical helpers + one per-frame upload, all verbatim
from a branch where they demonstrably worked. If the orchestrator scopes this
phase to *just the chunk layer* (per recommendation C), it is a low-risk,
high-confidence port and the user gets both symptoms fixed. The temptation to
also "finish" the block/voxel layer in the same phase is exactly the
phase-sequencing trap 3g § 6.6 described — each phase locally defensible, the
seams accumulating rot. Resist it. Land the chunk layer; route the rest.
