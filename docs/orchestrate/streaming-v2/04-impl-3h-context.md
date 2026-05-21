# Phase 3h — context bundle: streaming GPU buffer address-scheme reunification

This is the canonical context bundle for Phase 3h of the `streaming-v2`
orchestration. Every non-review agent in this phase reads this file first.
It is self-contained — readable cold by any agent.

> **This is a significant task in computer graphics — be vigilant; verify
> every `file:line` reference with Read/Grep before citing or relying on it.**

`01-context.md` (the orchestration's original Phase-2-era bundle) is **stale**
for this phase — its S2 hypothesis was struck by the 3g diagnosis, and its
WRITE-path A/B/C framing predates the snapshot-framework deletion. Do not use
it as context for Phase 3h. Use this file.

---

## Worktree

- **Branch:** `feat/streaming-v2`.
- **Worktree (work here):** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/`.
- All paths in this document are relative to that worktree unless prefixed
  absolute.

---

## Restated goal

Reunify the streaming GPU `chunks` / `blocks` / `voxels` buffer addressing onto
**one** coherent scheme across the WRITE / APPLY / RENDER / PRODUCER sites.

User direction, verbatim:

> "so streaming, i think we should finish the rebase-reapplication"

> "the agent should've ported the codebase as-is without asking these questions."

> "it is a faithful port, it faithfully implements the method, then expands upon it"

> "lets establish clear performance budgets in projects claude.md - 240+FPS
> budget on this machine, ~1GB total VRAM budget"

## Two observed symptoms — both must resolve

These are **observed symptoms, not hypotheses**. Investigate each against the
code.

1. **Brush edit does not render.** On the streaming preset
   (`GridPreset::ProceduralStreaming`) an editor brush edit's CPU write lands
   (`voxels_cpu` / `blocks_cpu` / `pending_edits` all grow) but the GPU renders
   no coherent cube where the brush hit. The `--streaming-mouse-pick` e2e
   gate's framebuffer clause FAILs ×3 deterministically (rect mean per-pixel
   RGB Δ ≈ 7.4 < 8.00 floor); its analytical clause (`hover_hit + brush_fired`)
   PASSes. **Traced** by the 3g diagnosis — see "Grounding" below.

2. **World shifts on camera reposition.** User live-visual check, 2026-05-21,
   verbatim: *"the streaming however is broken - every reposition the world
   moves forward."* On camera reposition the streamed world appears to shift
   forward instead of staying fixed in world space. **This symptom is
   UNTRACED** — the 3g diagnosis traced symptom 1 only; symptom 2 was reported
   afterward. Trace it from the code in this phase. The 3g diagnosis § 3.2
   documents a grounded factual finding (the producer writes `chunks[]` at a
   window-local-addressed flat index while the renderer reads `chunks[]` at a
   flat-world index, so producer-writes and renderer-reads disagree whenever
   the window origin is non-zero — and the preset boots with origin near
   world-centre); read § 3.2 as existing factual material and determine from
   the code whether the address-scheme reunification resolves symptom 2 or
   whether it needs separate treatment in this phase.

---

## Grounding — the committed 3g diagnosis (read it, do not re-derive it)

`docs/orchestrate/streaming-v2/04-impl-3g-write-render-diagnosis.md` is a
**completed, committed factual data-flow trace** of symptom 1. It is the
grounding for this phase, not a hypothesis to re-derive. Its load-bearing
findings:

- The streaming GPU `chunks`/`blocks`/`voxels` buffers are written by
  **three-to-four mutually-incompatible addressing schemes** (the canonical
  "dual addressing schemes for one buffer" foundation-rot smell):
  - CPU edit WRITE path (`streaming::chunk_index::streaming_chunk_index`) —
    **slot-major** (`slot · CHUNKS_PER_SLOT + chunk_in_seg_idx`).
  - GPU edit APPLY path (`world_change.wgsl::streaming_chunk_index_wc`) —
    **flat full-world**.
  - GPU renderer READ path (`world_data.wgsl`) — **flat full-world**.
  - GPU producer — internally split: `chunks[]` flat-window-local, bounds
    dispatches slot-major, block/voxel content append-allocated.
- The brush edit's GPU `apply_*_change` writes land at slot-major offsets the
  renderer never reads — `slot·4096+240 = 1052544` has no integer slot
  solution. The cube is absent because the edit is applied to addresses the
  renderer does not read.
- Root cause: Phase 3d collapsed the GPU side to flat ("always-streaming"
  reframing) but left the CPU resolver + `lib.rs` SSoT comment + the
  `cpu_and_wgsl_chunk_index_agree` test all slot-major. Phase 3e then
  port-as-is'd OLD's slot-major CPU path back in — coherent on OLD's
  slot-major GPU, incoherent on NEW's post-3d flat GPU.
- The prior suspect `change_handler.rs` flat-index BFS (`01-context.md` S2)
  was **tested and CLEARED** — it operates entirely in group-position space,
  not buffer addresses. Do not reopen S2.
- § 5 enumerates the five sites that must move together; § 6.1 documents the
  `cpu_and_wgsl_chunk_index_agree` test as a "ghost-pinning" test that
  re-implements the pre-3d shader inline instead of reading the real shader.

---

## Reuse audit summary (`04-impl-3h-reuse-audit.md` — read it in full)

The Phase 3h re-implementation audit (`04-impl-3h-reuse-audit.md`) verified the
five sites against code at HEAD and against the OLD `feat/streaming-world`
branch. Its conclusions:

- **The scheme is slot-major end-to-end, port-as-is from OLD.** The OLD branch
  (`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`) had a
  complete, working slot-major implementation across all three WGSL files +
  the `window_indirection` GPU binding 8. That is the verbatim restoration
  target.
- **NEW's CPU page-table is already intact and correct** — `WindowedSlotMap`,
  `streaming_chunk_index` (`crates/bevy_naadf/src/streaming/chunk_index.rs`),
  `indirection_buffer()` (`crates/bevy_naadf/src/streaming/windowed_slot_map.rs:189`).
  It was never broken. Only the GPU consumers were deleted by Phase 3d. The
  `window_indirection` CPU data is already extracted to the render world each
  frame (`producer.rs:197` passes `&streaming_extract.window_indirection`).
- **Audit's five-step fix shape** (the audit's "Top reuse recommendation" —
  this is the audit's recommendation surface, the architect owns the final
  plan):
  1. Restore `@group(0) @binding(8) window_indirection` in the three WGSL
     files and their Rust bind-group descriptor sites (8 commented-out
     `// slot 8 gone` sites — see checklist below).
  2. Port OLD's `streaming_chunk_index_cc` / `streaming_chunk_index_wc` /
     `streaming_chunk_index` into the three WGSL files (always-streaming
     variant — NEW has no non-streaming branch).
  3. Upload the GPU `window_indirection_buffer` per frame from
     `WindowedSlotMap::indirection_buffer()`.
  4. Rewrite `cpu_and_wgsl_chunk_index_agree` to pin against the real shader,
     not an inline re-impl.
  5. Update the `lib.rs:131-149` SSoT comment to reflect slot-major GPU side.
- **Audit sharpened the diagnosis:** in `world_change.wgsl`, only
  `apply_chunk_change` / `apply_group_change` are mis-addressed — they call
  `streaming_chunk_index_wc`. `apply_block_change` / `apply_voxel_change`
  already consume the CPU-supplied slot-major `change_pointer` directly and
  need no formula change.
- **Audit perf-budget flag (for the architect to quantify):** NEW's
  `VOXEL_U32S_PER_CHUNK_BUDGETED = 2048` (OLD's was 64). The architect must
  compute the slot-major `chunks`/`blocks`/`voxels` buffer VRAM under the
  restored scheme and report whether it fits the ~1 GB total-VRAM budget.
  Slot-major caps the buffers to the residency window (`MAX_SLOTS` slots)
  rather than the full 256·32·256 world — quantify the actual numbers.

### The 8 `// slot 8 gone` restoration-checklist sites (from the audit)

`render/prepare/world.rs:145,548,621` · `render/pipelines.rs:442` ·
`render/construction/chunk_calc.rs:95` · `render/construction/mod.rs:1602` ·
`crates/bevy_naadf/src/assets/shaders/world_change.wgsl:131-138` ·
`crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl:142-146`.
(Verify each — files may have moved since the audit.)

---

## Required reading (in order)

1. `docs/orchestrate/streaming-v2/04-impl-3h-context.md` — this file.
2. `docs/orchestrate/streaming-v2/04-impl-3h-reuse-audit.md` — the Phase 3h
   audit: candidate table, borderline calls, side notes.
3. `docs/orchestrate/streaming-v2/04-impl-3g-write-render-diagnosis.md` — the
   committed grounding diagnosis; § 3 table, § 3.2, § 5, § 6.1 are
   load-bearing.
4. **OLD branch slot-major WGSL — the port-as-is restoration target.** At
   `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`:
   `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl` (slot-major
   `streaming_chunk_index_cc` + binding 8), `.../world_change.wgsl`
   (`streaming_chunk_index_wc`), `.../world_data.wgsl` (`streaming_chunk_index`
   + `streaming_chunk_load`). Also OLD's `render/construction/mod.rs`
   `window_indirection_buffer` GPU resource + binding wiring.
5. The current NEW-branch sites at the 8 `// slot 8 gone` checklist locations
   + the five sites in the 3g diagnosis § 5.
6. Project `CLAUDE.md` (worktree root) — "Performance budgets",
   "Port-as-is discipline", "Verification discipline".

---

## Constraints & forbidden moves

- **Port-as-is discipline (binding, project `CLAUDE.md`).** The scheme is
  slot-major end-to-end, ported as-is from OLD `feat/streaming-world`. Do NOT
  design a fresh addressing scheme. Architectural divergence from OLD's
  documented-working solution requires explicit user authorization citing a
  specific reason (perf-budget violation, mobile-binding-cap violation,
  missing capability) — not "a different framework is cleaner". The one known
  structural delta to accommodate: NEW is **always-streaming** (no
  non-streaming dual-mode branch); OLD still had one. The always-streaming
  variant of OLD's slot-major code drops/deadens OLD's `arrayLength(...) <= 1u`
  non-streaming branch — that is a faithful simplification of the port, not a
  divergence.
- **Performance budgets (binding, project `CLAUDE.md`).** ≤ 4.17 ms/frame
  steady-state (240+ FPS); ≤ ~1 GB total VRAM across all GPU allocations;
  per-frame GPU→CPU readback kept within the frame-time budget (per-admission
  GiB-class transfers are forbidden — that was the 3c-tail-C / snapshot
  violation already deleted). The reunification must not reintroduce a
  perf-budget violation.
- Do NOT re-derive the 3g diagnosis — it is committed grounding. Do NOT
  reopen S2 (`change_handler.rs` flat-index BFS) — 3g tested and cleared it.
- Do NOT cross-reference OTHER orchestration sessions' `docs/orchestrate/`
  directories as canon. The OLD branch's `docs/orchestrate/` are historical
  journals from a different session — you may read them for orientation but
  verify every load-bearing claim against the OLD branch's actual **code**
  (`file:line`) before relying on it. The OLD branch's *code* (its slot-major
  shaders) IS source-of-truth for the port; its docs are not.
- Do NOT lower the `--streaming-mouse-pick` gate's rect-Δ floor (8.00) or
  otherwise weaken any e2e gate's signal. A genuine gate-timing correction
  (the 3g § 6.2 note: the gate fires the pick mid-cold-start so before/after
  captures straddle terrain convergence) is legitimate IF it materially
  cleans the measurement — but it closes nothing on its own.
- **Verification discipline (binding, project `CLAUDE.md`).** Never run
  `cargo run --bin bevy-naadf` as verification — it proves nothing. The
  verification surface is `cargo build --workspace`, `cargo test --workspace
  --lib`, and `cargo run --bin e2e_render -- <mode>`. Wrap every `cargo run`
  in `timeout 200s`. If a runtime behaviour needs programmatic proof and no
  e2e gate covers it, add a gate to `e2e_render` — do not smoke the binary.
  The live visual check is the user's.

---

## Phase 3h plan

- **Design** (`delegate-architect` → `04-impl-3h-design.md`): trace symptom 2
  from code; produce the precise port-as-is slot-major restoration plan
  across all five sites + the `window_indirection` GPU binding/upload + the
  `cpu_and_wgsl_chunk_index_agree` test rewrite + the `lib.rs` SSoT comment;
  quantify the slot-major VRAM against the ~1 GB budget; HARD GATE on the
  design.
- **Impl** (`general-purpose` → `04-impl-3h-impl.md`): apply the restoration;
  run the verification surface; the `--streaming-mouse-pick` gate must go to
  FULL PASS ×3 deterministic.
- **User live-visual gate**: streaming preset walkback + edit — confirms
  symptom 1 (cube renders) and symptom 2 (world stays fixed on reposition).

---

## Phase 3h scope decision (user, 2026-05-21) — BINDING

The architect's `04-impl-3h-design.md` § 7.2 + Side note A established that
NEW's GPU producer/renderer block/voxel layer (an append-cursor + hash-map
allocator, with the block pointer baked into the chunk word and the renderer
pointer-following) is **genuinely different** from OLD's pure-spatial R26 — so
"port-as-is the full OLD slot-major scheme end-to-end" ports cleanly for the
`chunks` layer but collides at the block/voxel layer.

The orchestrator asked the user how to scope Phase 3h's block/voxel layer.
**User picked "Chunk layer only"** (the architect's recommended option 3). This
is a **user-authorized divergence** from the project `CLAUDE.md` "Port-as-is
discipline" full-port default, made with eyes open. Binding for every
downstream Phase 3h dispatch:

- **IN SCOPE** — restore slot-major addressing + the `window_indirection` GPU
  binding/upload for the **`chunks` buffer only**: the chunk-layer sites of the
  design's § 2–§ 6 — CPU WRITE doc/test (§ 3), GPU PRODUCER `chunk_calc.wgsl`
  (§ 4.1), GPU APPLY `world_change.wgsl` (§ 4.2), GPU RENDER `world_data.wgsl` +
  `ray_tracing.wgsl` (§ 5.1), the `window_indirection` GPU buffer + per-frame
  upload + the 5 Rust bind-descriptor sites (§ 5.2–§ 5.3), the
  `cpu_and_wgsl_chunk_index_agree` test rewrite (§ 6.1), the `lib.rs` SSoT
  comment (§ 6.2). This fixes **both** observed symptoms — both are chunk-layer
  addressing bugs.
- **EXPLICITLY OUT OF SCOPE — separate follow-up phase, do NOT touch:** the
  block/voxel allocator consolidation (design § 7.2 / Side note A) and the
  ~1 GB total-VRAM budget violation (design § 7 — slot-major does not change
  buffer sizes because the streaming window equals the whole world). NEW's
  existing append-cursor block/voxel allocator + pointer-following renderer
  block/voxel descent are **KEPT as-is**.
- The design's `apply_block_change` / `apply_voxel_change` "no formula change"
  call (§ 4.2) holds under this scope: the edit path bakes a slot-major-derived
  block pointer into the new chunk word and the renderer follows it —
  self-consistent for edits.
