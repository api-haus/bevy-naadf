# Phase 3g — diagnosis of the streaming brush WRITE→render gap

**Phase:** diagnostic (diagnose-first). **Worktree:**
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2`. **Branch:**
`feat/streaming-v2`. **Brief:** `04-impl-3g-brief.md`. HEAD `17d357d`.

**Status: DIAGNOSIS COMPLETE — NO FIX APPLIED (routed).** The framebuffer
clause does not fail because of a contained one-formula bug. It fails because
the GPU `chunks` / `blocks` / `voxels` buffers are written by **three
mutually-incompatible addressing schemes** — and the streaming brush edit's
WRITE path uses the one scheme the GPU producer and the GPU renderer do **not**
use. This is multi-site foundation rot (the canonical "dual addressing schemes
for one buffer" smell from project `CLAUDE.md`), and the brief's "Fix scope"
section explicitly routes a deep / multi-site gap to a write-up, not a
speculative fix. No source files were edited.

The prior docs' named suspect — `change_handler.rs`'s "flat-index BFS" (Phase 3f
§ 6.3, `01-context.md` S2) — was tested against the code and **cleared**: it is
not the cause (see § 2).

---

## 1. Verification — current gate state (re-confirmed, no changes made)

All `cargo run` wrapped in `timeout 200s`. Host GPU: NVIDIA RTX 5080.

- `cargo build --workspace` — clean, `Finished` 0 errors / 0 warnings (0 crates
  recompiled — no source touched).
- `cargo test --workspace --lib` — **271 passed, 1 ignored** (the pre-existing
  `#[ignore]`). No regressions.
- `cargo run --bin e2e_render -- baseline` — **PASS**. Region luminance
  emissive 247.5 / solid 243.7 / sky 202.9; 100 % non-black.
- `cargo run --bin e2e_render -- --oasis-edit-visual` — **PASS**. Rect mean
  per-pixel RGB Δ = 131.87 (floor 8.00); full-frame Δ = 31.25.
- `cargo run --bin e2e_render -- --streaming-mouse-pick` ×3 — verbatim:

  > Run 1: `pick_and_dispatch_brush returned — hover_hit = Some(RayHit {
  > world_pos: Vec3(2049.02, 252.00255, 2048.0), voxel_pos: IVec3(2049, 252,
  > 2048), normal: Vec3(-0.005000024, 0.9999875, -1.19209275e-7), voxel_type:
  > VoxelTypeId(1), distance: 204.0 }), brush_fired = true, brush_world_pos =
  > Some(Vec3(2049.02, 252.00255, 2048.0)); voxels_cpu 0→125829088 (+125829088),
  > blocks_cpu 0→3932160 (+3932160), pending_edits batches 0→1 (+1)`
  > `streaming-mouse-pick gate FAIL — framebuffer assertion failed (mean delta
  > below floor). ... rect mean per-pixel RGB Δ=7.55 (floor=8.00); full-frame
  > mean per-pixel RGB Δ=6.20.`
  >
  > Run 2: `... rect mean per-pixel RGB Δ=7.36 (floor=8.00); full-frame ... Δ=6.15.`
  >
  > Run 3: `... rect mean per-pixel RGB Δ=7.36 (floor=8.00); full-frame ... Δ=6.14.`

  Both clauses, ×3: **analytical PASS ×3** (`hover_hit = Some`,
  `brush_fired = true`), **framebuffer FAIL ×3** (rect Δ 7.55 / 7.36 / 7.36 <
  8.00). Deterministic. This reproduces the brief's stated symptom exactly.

The verification surface is unchanged from Phase 3f. The gate was not edited.

---

## 2. Staged data-flow trace — observed values, stage by stage

The brief's four data-flow stages, traced against the code at HEAD `17d357d`,
with the runtime values from the gate's edit (camera `(2048, sea_level+200,
2048)`; hit `voxel_pos = (2049, 252, 2048)`).

### Stage 0 — the edited cell, in every coordinate unit

- Hit voxel `(2049, 252, 2048)`. Brush = Chebyshev-radius-8 cube
  (`streaming_mouse_pick.rs:73`), so the touched voxels span roughly
  `(2041..2057, 244..260, 2040..2056)`.
- Voxel `(2049, 252, 2048)` → chunk `(2049/16, 252/16, 2048/16) = (128, 15,
  128)`.
- Chunk `(128, 15, 128)` → world segment `(128/16, 15/16, 128/16) = (8, 0, 8)`
  (`SEGMENT_CHUNKS = 16`, `residency.rs:43`).
- Chunk-in-segment `(128 % 16, 15 % 16, 128 % 16) = (0, 15, 0)`;
  `chunk_in_seg_idx = 0 + 15·16 + 0·256 = 240` (`chunk_index.rs:102-103`).

### Stage 1 — `WorldData::set_voxels_batch` emits the `EditBatch`

`set_voxels_batch` (`world/data.rs:843-1119`) runs. Observed: `pending_edits`
grows `0→1` batch, `voxels_cpu 0→125829088`, `blocks_cpu 0→3932160` (gate log,
all 3 runs). The CPU WRITE path **does run and does produce a non-empty
batch**. The edit *lands* on the CPU side.

The `EditBatch` pointers it emits, traced through the code:

- `chunk_idx_spatial` (`world/data.rs:888-902`) — under streaming
  (`window.capacity() > 1`) this is **`streaming::chunk_index::streaming_chunk_index`**,
  which returns `slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`
  (`chunk_index.rs:104`; `CHUNKS_PER_SLOT = 4096`, `lib.rs:155`). For chunk
  `(128, 15, 128)` this is **`slot · 4096 + 240`**, where `slot` is the
  residency slot bound to world-segment `(8, 0, 8)`.
- Mixed-block voxel pointer (`world/data.rs:950-952`):
  `voxel_ptr_spatial = chunk_idx_spatial · VOXEL_U32S_PER_CHUNK_BUDGETED +
  block_pos_flat · VOXEL_U32S_PER_BLOCK` — i.e. derived **entirely from
  `chunk_idx_spatial`** (`= slot·4096+240`).
- Block pointer (`world/data.rs:1035`): `block_ptr = chunk_idx_spatial ·
  BLOCKS_PER_CHUNK`.
- These pointers are pushed verbatim into `batch.changed_voxels[0]` /
  `batch.changed_blocks[0]` (`world/data.rs:981`, `:1039`) and the
  `changed_chunks` entry carries `pack_chunk_pos((128,15,128))` +
  `new_chunk_value` (`world/data.rs:1061-1064`).

**So every WRITE-path pointer is anchored to `slot` — the residency slot
index.** This is the "slot-major R26 spatial layout" the `lib.rs:131-149`
comment block documents.

### Stage 2 — extract to render world + change-groups

`extract_world_changes` (`render/construction/extract.rs:133-271`) drains
`pending_edits.batches` into `ConstructionEvents` and runs
`compute_change_groups`.

`compute_change_groups` (`change_handler.rs:127-292`) was the prior docs'
named suspect. **Tested and cleared.** Observed facts from reading the code:

- Its input is `&[[u32;3]]` — deduplicated **group positions**
  (`extract.rs:223-229`), each `= chunk_pos / 4` (`world/data.rs:1107-1111`).
  Not flat indices.
- Its internal `distance[]` is sized to `size_in_groups` and the BFS is purely
  local in group-position space; `group_index` (`change_handler.rs:57-59`) is a
  scratch index into that local array, never used as a buffer address.
- Its output `entries` carry `pack_chunk_pos(group_pos)` — **packed group
  positions** (`change_handler.rs:288`), preset-agnostic.
- The GPU `apply_group_change` (`world_change.wgsl:340-349`) unpacks that group
  position and recomputes `chunk_pos = group_pos·4 + local_id`.

`compute_change_groups` operates entirely in world chunk-space group
coordinates and emits world chunk-space group coordinates. There is no
flat-vs-spatial buffer-address mismatch inside it. The Phase 3f § 6.3 / S2
"flat-index BFS under streaming mis-routes the AADF recompute" hypothesis is a
**misdiagnosis** — verified false against the code. S2 can be struck.

### Stage 3 — the GPU `naadf_world_change` dispatch applies the change

The 4 W2 entry points in `world_change.wgsl` consume the uploaded
`changed_chunks` / `changed_blocks` / `changed_voxels` and write the world
buffers:

- `apply_chunk_change` (`world_change.wgsl:479-498`): `chunk_idx =
  streaming_chunk_index_wc(chunk_pos)`, then `chunks[chunk_idx] = ...`.
- `apply_group_change` (`world_change.wgsl:362-425`): same
  `streaming_chunk_index_wc`, then `chunks[chunk_idx] = ...`.
- `apply_block_change` (`world_change.wgsl:511-549`): `blocks[change_pointer +
  local_index] = ...` — `change_pointer` is the CPU-supplied
  `changed_blocks_dynamic[edit_base]` (= `block_ptr` from Stage 1).
- `apply_voxel_change` (`world_change.wgsl:563-611`): `voxels[change_pointer +
  local_index] = ...` — `change_pointer` = `changed_voxels_dynamic[edit_base]`
  (= `voxel_ptr_spatial` from Stage 1).

**`streaming_chunk_index_wc` (`world_change.wgsl:144-148`) is a FLAT
full-world index:**

```wgsl
fn streaming_chunk_index_wc(chunk_pos: vec3<u32>) -> u32 {
    return chunk_pos.x
         + chunk_pos.y * params.size_in_chunks.x
         + chunk_pos.z * params.size_in_chunks.x * params.size_in_chunks.y;
}
```

`size_in_chunks = (256, 32, 256)`. For chunk `(128, 15, 128)`:
`128 + 15·256 + 128·256·32 = 128 + 3840 + 1048576 = 1052544`.

The WGSL comment at `world_change.wgsl:131-138` is explicit that Phase 3d's
always-streaming reframing **dropped the slot-indexed branch** — *"the producer
writes `chunks` at flat-spatial positions and every W2 entry point here
consults the same flat-spatial layout."*

### Stage 4 — the renderer reads the world buffers

`world_data.wgsl:136-148` (verified): the renderer reads `chunks` / `blocks` /
`voxels` at the **standard flat full-world** index — `flatten_index(chunk_pos,
size_in_chunks.x, size_in_chunks.x·size_in_chunks.y)`. Phase 3d removed the
`window_indirection` binding + slot helpers from `world_data.wgsl` too.

---

## 3. Where the data flow breaks — the observed delta

The break is **between Stage 1 and Stage 3** — the WRITE path emits pointers in
a coordinate scheme the GPU apply/render path does not use.

| Producer of an address | Function | Scheme | Value for chunk `(128,15,128)` |
|---|---|---|---|
| CPU edit WRITE path | `streaming_chunk_index` (`chunk_index.rs:51`) | **slot-major** `slot·4096 + chunk_in_seg_idx` | `slot·4096 + 240` |
| GPU edit APPLY path | `streaming_chunk_index_wc` (`world_change.wgsl:144`) | **flat full-world** | `1052544` |
| GPU renderer READ path | `world_data.wgsl:136-148` flat | **flat full-world** | `1052544` |
| GPU producer chunk write | `chunk_calc.wgsl:455-457` flat | **flat — window-local-addressed** | (see § 3.2) |

`apply_chunk_change` / `apply_group_change` write `chunks[1052544]`.
`apply_block_change` / `apply_voxel_change` write `blocks[]` / `voxels[]` at
`block_ptr` / `voxel_ptr_spatial`, both `= slot·(…) + …`. The renderer reads
`chunks[1052544]` and follows *its* `.x` block pointer.

For the WRITE to render, the slot-major address would have to equal the
flat-world address: `slot·4096 + 240 = 1052544` ⇒ `slot = 1052304/4096 =
256.91…` — **not an integer for any slot value**. The two addresses are
**provably incapable of coinciding** for this chunk. The brush edit's
`apply_chunk_change` / `apply_block_change` / `apply_voxel_change` writes land
at GPU buffer offsets the renderer never reads — and stomp whatever *other*
chunk's content happens to live at the slot-major offsets, somewhere off-frame
or scattered. This is exactly the observed framebuffer signature: a diffuse
sub-floor delta with no concentrated cube stamp where the brush hit.

### 3.1 The root cause — Phase 3d split the address scheme on the GPU only

`lib.rs:131-149` (the SSoT comment block) still declares:

> *"The streaming preset addresses its GPU `chunks` / `blocks` / `voxels`
> buffers in slot-major R26 spatial layout … `slot_idx · CHUNKS_PER_SLOT +
> chunk_in_seg_idx` … These constants are consumed by the WGSL
> `streaming_chunk_index*` family (`world_data.wgsl`, `world_change.wgsl`,
> `chunk_calc.wgsl`)."*

But Phase 3d (`01-context.md` § 6, the always-streaming reframing — *"the app
is always streaming, there is no going back"*) **collapsed the WGSL
`streaming_chunk_index*` family to flat full-world indexing** and removed the
`window_indirection` binding. After Phase 3d the GPU side is no longer
slot-major — `lib.rs:131-149` is stale, and `chunk_index.rs:1-13`'s claim that
it "Mirrors `world_change.wgsl:143-169` 1:1" is **false** (it mirrors the
*pre-3d* slot-major shader).

Phase 3e then ran "port-as-is" from the OLD `feat/streaming-world` branch. The
OLD branch **never did Phase 3d's always-streaming flat collapse** — its WGSL
was still slot-major, so its CPU `streaming_chunk_index` (slot-major) matched
its GPU. Phase 3e ported that slot-major CPU resolver verbatim onto the NEW
branch, whose GPU Phase 3d had already switched to flat. The port was faithful
to OLD; it was **not coherent with the NEW branch's post-3d GPU side**. The
result is the half-and-half address scheme above: GPU flat, CPU edit-path
slot-major.

This is a port-as-is collision: 3d changed the contract; 3e re-introduced a
caller bound to the *old* contract. Neither phase's gate caught it because the
Phase 3d gate that "FULL PASSed" did so on the **snapshot framework** (a third,
since-deleted scheme — see § 3.3), and Phase 3e's gate FAILed on the *analytical*
clause (`ray_traversal -> None`), which masked the WRITE→render mismatch
entirely. Phase 3f cleared the analytical mask; 3g is the first phase in which
the WRITE→render mismatch is the *only* thing the gate sees.

### 3.2 The GPU producer is itself internally inconsistent (a fourth wrinkle)

While tracing Stage 3 the producer revealed a *second*, independent
inconsistency — flagged here because any fix must account for it:

- `chunk_calc.wgsl::calc_block_from_raw_data` writes `chunks[chunk_idx]` with
  `chunk_idx = chunk_pos.x + chunk_pos.y·256 + chunk_pos.z·256·32` and
  `chunk_pos = group_id + params.chunk_offset` (`chunk_calc.wgsl:387,455-458`).
- The streaming producer sets `chunk_offset = group_offset_in_chunks`
  (`producer.rs:285`), and `group_offset_in_chunks` is the **window-local**
  segment position × 16 (`producer.rs:226-233`: `local = world_seg − origin`).
  So the producer writes `chunks[]` at a flat index addressed by **window-local
  segment coordinates**, not world coordinates.
- But the same producer dispatches `block_bounds` / `voxel_bounds` with
  `dispatch_offset = slot.0 · CHUNKS_PER_SEGMENT` / `slot.0 ·
  BLOCKS_PER_SEGMENT` (`producer.rs:267,287,351`) — **slot-major**.
- And the per-chunk block/voxel content in `calc_block_from_raw_data` is
  written via **atomic-append cursors** (`insert_block_index`,
  `block_voxel_count[1]` — `chunk_calc.wgsl:443-445,464-465`), i.e. an
  allocation order with no spatial relationship to either chunk-space scheme.

So even the GPU producer does not have one self-consistent layout: `chunks[]`
is flat-window-local, the bounds dispatches are slot-major, block/voxel content
is append-allocated. The renderer reads `chunks[]` flat-**world** (`world_seg`,
not window-local) — so unless the window origin is `(0,0,0)` the producer's
own writes and the renderer's own reads also disagree. (The streaming preset
boots with origin near world-centre, so this is live, not hypothetical.)

This is why the brief's option "the data is right but the renderer mis-reads
it" cannot be the fix either: there is no single coordinate the buffers are
all in. **The whole streaming GPU buffer addressing is rotten** — multiple
half-finished schemes from 3a (slot-major design), 3c-tail-B (producer arm),
3d (flat collapse), and 3e (slot-major CPU re-port) layered on top of each
other.

### 3.3 Why Phase 3d "FULL PASSed" and 3e/3f/3g do not

Phase 3d's `--streaming-mouse-pick` FULL PASS (rect Δ 12-17, README line 58)
was on the **`WorldDataSnapshot` framework** — a per-admission GPU→CPU readback
that copied the *whole* GPU world buffer back to the CPU each cycle. With the
snapshot present, the brush read pre-edit content from the snapshot and the
edit's `apply_*_change` writes were *also* mirrored through the snapshot path;
the framework papered over the address-scheme split by carrying its own dense
copy. That snapshot framework is the **~1.5 GiB/cycle perf-budget violation**
Phase 3e was commissioned to delete (`CLAUDE.md` → "Performance budgets",
canonical violation). Deleting it (correct) re-exposed the underlying
GPU-buffer address-scheme split that the snapshot had been masking. The split
was always there; the snapshot hid it; 3d's "PASS" was the framework's, not
the WRITE path's.

---

## 4. Hypothesis the observed delta supports

The framebuffer clause fails because the streaming brush edit's
`apply_chunk_change` / `apply_block_change` / `apply_voxel_change` GPU writes
land at **slot-major** buffer offsets (`slot·4096+240` and derivatives), while
the GPU producer wrote terrain at **flat / window-local / append-allocated**
offsets and the renderer reads at **flat-world** offsets. The edit is applied
to the GPU buffers — but to the wrong cells. The renderer never reads the cells
the edit wrote; it reads the producer-written cells, which the edit did not
touch. Hence: brush CPU-write lands (`pending_edits`, `voxels_cpu`,
`blocks_cpu` all grow — Stage 1 confirmed), but no coherent cube renders.

The diffuse sub-floor delta (rect Δ ≈ 7.4, no concentrated cluster) is the
*secondary* effect: the misdirected `apply_*_change` writes corrupt unrelated
cells scattered across the buffer, and — as Phase 3f § 6.2 separately noted —
the pick fires at f≈130 mid-cold-start so the before/after captures also
straddle terrain convergence. Both contribute noise; neither is the cube.
**The cube is absent because the edit was applied to addresses the renderer
does not read** — not because the change-group BFS mis-routed (it didn't,
§ 2) and not *primarily* because of cold-start timing (that is a real but
secondary measurement-pollution issue — see § 6.2).

---

## 5. Fix scope decision — ROUTED, not fixed

Per the brief's "Fix scope": *"If the diagnosis reveals the gap is deep /
multi-site … STOP after the diagnosis and write it up — do not grind a
speculative fix."*

This gap is deep and multi-site. It is **not** a one-formula correction:

1. The WRITE path (`world/data.rs::set_voxels_batch` / `set_chunks_uniform_batch`
   via `streaming::chunk_index::streaming_chunk_index`) is slot-major.
2. The GPU apply path (`world_change.wgsl::streaming_chunk_index_wc` + the 4
   entry points) is flat-world.
3. The GPU renderer (`world_data.wgsl`) is flat-world.
4. The GPU producer is internally split — `chunks[]` flat-window-local,
   bounds dispatches slot-major, block/voxel content append-allocated
   (§ 3.2).
5. The SSoT documentation (`lib.rs:131-149`) and the cross-language pin
   (`chunk_index.rs` + its `cpu_and_wgsl_chunk_index_agree` test, which
   re-implements the *pre-3d* slot-major WGSL inline at lines 186-207 and so
   passes against a stale shadow) both still describe the slot-major scheme
   that Phase 3d abandoned on the GPU.

Closing the framebuffer clause requires **picking one addressing scheme and
making all five sites agree on it** — a coherent WRITE/READ/producer/render
address-scheme reunification. That is a design decision (which scheme:
flat-world? slot-major? window-local?) with budget implications (flat-world
`chunks` for a 256·32·256 world is 16 MiB — already allocated; slot-major caps
to the residency window — smaller; the mobile-256-MiB binding cap, per memory,
favours a windowed scheme). It is squarely an architect's call, not a diagnostic
agent's, and not a "contained fix" the brief authorised this phase to apply.

**No source files were edited.** No gate edited. No rect-Δ floor lowered.
The diagnosis is routed to the orchestrator for a Phase 3h (or a `/refactor`
of the streaming GPU-buffer addressing) decision.

### What a fix phase would have to settle

- **Choose the canonical scheme.** Recommendation surface, not a decision:
  slot-major matches the residency window's purpose and the mobile binding
  cap (memory: "Mobile 256 MiB binding cap"); flat-world is what the GPU side
  currently *mostly* is post-3d, but it allocates the full 16 MiB/512 MiB/1 GiB
  buffers the `baseline` log shows — which violates the ~1 GB total-VRAM budget
  before any streaming benefit. The OLD `feat/streaming-world` branch's working
  solution was slot-major end-to-end; that is the port-as-is precedent.
- Whichever scheme wins, **all five sites in § 5 must move together**, in one
  phase, with the `cpu_and_wgsl_chunk_index_agree` test rewritten to pin the
  *actual current* shader (not an inline re-impl that can silently drift —
  see § 6.1).
- The GPU producer's internal split (§ 3.2) must be resolved in the same
  phase or the producer-vs-renderer disagreement remains even with no edits.

---

## 6. Side notes / observations / complaints

### 6.1 `cpu_and_wgsl_chunk_index_agree` is a test that pins a ghost

`streaming/chunk_index.rs:170-233` `cpu_and_wgsl_chunk_index_agree` claims to
*"pin the CPU `streaming_chunk_index` against a verbatim re-impl of
`world_change.wgsl:143-169`."* It does not. It re-implements the **pre-3d
slot-major** WGSL inline (`chunk_index.rs:186-207`, `Some(slot * 4096 +
ci_idx)` at line 206) — but the *actual* `world_change.wgsl:144-148` at HEAD is
the flat formula `chunk_pos.x + chunk_pos.y·256 + chunk_pos.z·256·32`. The test
passes because both the CPU code and the inline "WGSL" re-impl are the same
slot-major formula — it pins CPU-against-CPU, not CPU-against-shader. It gave
false confidence through Phases 3d/3e/3f that the CPU resolver matched the
shader when Phase 3d had already made them disagree. **A cross-language test
must read the real shader text (or share a generated constant), never
re-implement it inline** — an inline re-impl drifts silently exactly when you
most need the test. This is the SSoT-divergence memory
(`feedback-ssot-vs-agentic-divergence`) in a new costume.

### 6.2 The gate fires the pick mid-cold-start — real, but secondary

Phase 3f § 6.2 flagged that `StreamingMousePickGate::frame_budget()` declares
`warmup: 200` (`streaming_mouse_pick.rs:360`) but routes through the 120-frame
Oasis warmup (`oasis_edit_visual_mode = true`, `streaming_mouse_pick.rs:132`),
so the pick fires at f≈130 while streaming cold-start is still draining
(`unfulfilled` reaches 0 only at f≈300). I confirmed the routing: the gate's
own `frame_budget` warmup is dead — the Oasis driver phases govern. The
before/after captures do straddle terrain convergence, and that *does* inflate
the full-frame Δ (≈6.1-6.2) with non-brush terrain-fill noise. **But it is
secondary.** Even with a perfectly-timed post-cold-start capture, the cube
would still not render — the edit is applied to addresses the renderer never
reads (§ 3-4). Fixing only the gate timing would not lift the rect Δ over 8.00.
The brief explicitly permits a gate-timing correction "IF the diagnosis shows
it materially pollutes the measurement" — it pollutes the *full-frame* Δ
(a diagnostic-only number, not gated) but the *rect* Δ failure is the address
mismatch, not timing. I did **not** touch the gate: a timing fix in isolation
would convert a true-negative into a still-true-negative with a cleaner number,
which is cosmetic, not a fix. When the address scheme is reunified, the gate
timing should be corrected *in the same phase* so the rect Δ measurement is
clean — but on its own it closes nothing.

### 6.3 S2 / `change_handler.rs` flat-index BFS — struck

Phase 3f § 6.3 and `01-context.md` S2 name `compute_change_groups`'s
"world-flat chunk indexing" as the probable WRITE-path root cause. § 2 above
verified against the code that this is false: `compute_change_groups` takes and
emits **group positions**, its internal flat `distance[]` is local scratch, and
the GPU `apply_group_change` consumes packed group positions. It is
preset-agnostic and correct. The `// flat indices` comment at
`change_handler.rs:137` refers to a *local Vec of scratch indices*, not buffer
addresses — it was misread by a prior agent into a load-bearing-sounding
suspect. **S2 can be closed as a misdiagnosis.** The brief was right to instruct
"treat that as an unverified guess to test, not a conclusion to implement."

### 6.4 `lib.rs:131-149` SSoT comment is stale and actively misleading

The "R26 spatial-pointer constants (SSoT)" comment block asserts the GPU buffers
are slot-major and that the WGSL `streaming_chunk_index*` family consumes the
constants that way. Phase 3d falsified the GPU half of that claim and the
comment was never updated. An agent reading `lib.rs` to understand the streaming
layout is told the opposite of what the shaders do. Whatever Phase 3h decides,
this comment must be rewritten to the truth — and ideally the constants and the
WGSL should share a generated SSoT so they cannot drift again.

### 6.5 This is the "dual addressing schemes for one buffer" smell, by the book

`CLAUDE.md` (global) → "Code criticism — smell-driven escape" names *"dual
addressing schemes for one buffer"* as a canonical foundation-rot smell that
warrants stopping and calling it rather than iterating inside. The streaming
GPU `chunks`/`blocks`/`voxels` buffers have **three-to-four** addressing
schemes (§ 3 table + § 3.2). Iterating with a one-line fix would not work —
it would just move which subset of the four sites agree. The honest call,
per that clause: this is rotten; the right move is a `/refactor` (or a
dedicated Phase 3h) that reunifies the streaming GPU-buffer addressing into one
scheme across WRITE / APPLY / RENDER / PRODUCER, with a real cross-language
SSoT test. The brush WRITE→render gap is a *symptom*; the address-scheme split
is the disease.

### 6.6 Subjective — the orchestration's phase sequencing planted this

3a designed slot-major. 3d collapsed the GPU to flat ("always-streaming") but
left the CPU resolver, `lib.rs` SSoT, and the cross-language test all
slot-major. 3e "port-as-is"'d the OLD slot-major CPU path back in, faithful to
a branch whose GPU was *also* slot-major — coherent on OLD, incoherent on the
post-3d NEW branch. Each phase was locally defensible; the seam between 3d's
flat collapse and 3e's slot-major re-port is where the rot crystallised, and no
gate caught it because the gate that would have (`--streaming-mouse-pick`
framebuffer clause) was masked first by the snapshot framework (3d) and then by
the analytical-clause failure (3e). Phase 3f doing its job — clearing the
analytical mask — is the only reason this is now visible. The diagnostic value
of 3f's isolation is real; the cost is that the WRITE→render gap is deeper than
any single phase's brief assumed.
