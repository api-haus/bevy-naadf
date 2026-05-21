# Phase 3g brief — diagnose the streaming brush WRITE→render gap

This is a significant task in computer graphics — be vigilant; verify every
`file:line` reference with Read/Grep before citing or relying on it.

## Symptom

On the streaming preset (`GridPreset::ProceduralStreaming`), an editor brush
edit's CPU-side write lands — `voxels_cpu`, `blocks_cpu`, and `pending_edits`
all grow — but the GPU does not render the edit as a coherent localized cube
stamp on the framebuffer. The `--streaming-mouse-pick` e2e gate's framebuffer
clause FAILs ×3 deterministically (rect mean per-pixel RGB Δ ≈ 7.27, floor
8.00); the delta heatmap shows the change diffuse across the whole frame, with
no concentrated cluster where a radius-8 cube at ~204 voxels distance should
appear.

The gate's analytical clause (`hover_hit + brush_fired`) PASSES — the pick
resolves, the brush fires, the edit reaches `WorldData`. The break is somewhere
between the CPU edit landing and the GPU rendering it.

## Factual change history (no hypotheses — these are the facts)

- The streaming editor mouse-pick and brush are exercised by the
  `--streaming-mouse-pick` gate (`crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs`),
  which drives a synthetic cursor through `editor::pick_and_dispatch_brush`.
- At Phase 3d (HEAD `5ea8edd`) this gate was FULL PASS — the framebuffer clause
  passed at rect Δ ≈ 12-17. The WRITE path at 3d consulted a `WorldDataSnapshot`
  resource ("Option B snapshot consultation").
- Phase 3e (HEAD `e7dd214`) deleted the `WorldDataSnapshot` framework and ported
  the OLD branch's `streaming_chunk_index` spatial-pointer WRITE path
  (`set_voxels_batch` / `set_chunks_uniform_batch` route chunk indices through
  `crate::streaming::chunk_index::streaming_chunk_index`). See
  `docs/orchestrate/streaming-v2/04-impl-3e-port-as-is.md`.
- Phase 3f (HEAD current) added a bounded per-pick GPU readback so the pick
  resolves over un-edited streaming terrain. It did NOT touch the WRITE path.
  See `04-impl-3f-bounded-pick-readback.md` — its § 4.3 + § 6.2 + § 6.3 record
  the framebuffer-clause failure and the contributors observed so far.
- `render/construction/change_handler.rs` is byte-identical between the NEW
  branch and the OLD `feat/streaming-world` branch — neither widened it for
  spatial addressing.

## Your job — observe before you fix

Follow diagnose-first discipline (the `/diagnose-first` skill methodology):
observe the actual data flow before forming any hypothesis, and form the
hypothesis from the observed delta — not from the prior docs' guesses.

The streaming brush edit data flow to trace, stage by stage, with the actual
runtime values at each stage:

1. `WorldData::set_voxels_batch` emits an `EditBatch` (changed_chunks /
   changed_blocks / changed_voxels — spatial pointers under streaming) into
   `pending_edits`.
2. The edit is extracted to the render world and turned into change-groups
   (`render/construction/change_handler.rs` `compute_change_groups`,
   `render/construction/extract.rs`).
3. The GPU `naadf_world_change` dispatch applies the change + recomputes AADFs.
4. The renderer reads the updated world buffers and draws the frame.

Establish, with observed values (not inference), WHERE the brush edit's data
stops matching what a coherent rendered cube stamp requires: are the EditBatch
spatial pointers correct? Do the change-groups cover the right chunks? Does the
GPU dispatch write the right addresses? Is the data right but the gate's
before/after capture timing straddling cold-start convergence (the 3f log § 6.2
flags the pick fires at f≈130 mid-cold-start) polluting the measurement?

`CLAUDE.md` → "Verification discipline": if a runtime behaviour needs
programmatic proof and no e2e gate covers it, **add a gate to `e2e_render`** —
do not smoke `cargo run --bin bevy-naadf`. The `--streaming-mouse-pick` gate
already captures pre/post framebuffers + analytical state; extend it or add a
focused gate if you need finer observation (e.g. dumping the EditBatch / the
GPU buffer at the spatial address post-dispatch).

## Fix scope

If the diagnosis lands a contained fix (one mis-indexed formula, one missing
spatial-widening, a gate-timing correction), apply it and re-verify. If the
diagnosis reveals the gap is deep / multi-site / a known-unsolved problem from
the OLD branch's orchestrations (OLD `streaming-edit-w2/05-impl-fix.md` § 4 ends
with the gate still FAILing on a GPU `apply_voxel_change` overwrite; OLD
`streaming-edit-mousepaint` was the follow-up and paused mid-pivot — read both,
as journal not canon, verifying against code), STOP after the diagnosis and
write it up — do not grind a speculative fix. A correct diagnosis the
orchestrator can route is worth more than a guessed fix.

Correcting a genuine bug in the gate's own timing (the gate declares
`warmup: 200` but the 3f log § 6.2 reports it routes the pick through a
120-frame Oasis warmup — verify) is a legitimate fix, not gate-gaming, IF the
diagnosis shows it materially pollutes the measurement. Do not lower the rect-Δ
floor or otherwise weaken the gate's signal.

## Verification (binding — `CLAUDE.md` → "Verification discipline")

- `cargo build --workspace` — clean.
- `cargo test --workspace --lib` — all pass.
- `cargo run --bin e2e_render -- baseline` — PASS.
- `cargo run --bin e2e_render -- --oasis-edit-visual` — PASS.
- `cargo run --bin e2e_render -- --streaming-mouse-pick` ×3 — report verbatim,
  both clauses. If a fix landed, the goal is FULL PASS ×3 deterministic.
- Confirm no perf regression: the `perf-obs:` lines must stay free of
  GiB-class-readback hitches; steady-state `dt_p50` ≈ 4.2-4.5 ms.
- Wrap each `cargo run` in `timeout 200s`. Never run `cargo run --bin bevy-naadf`.

## Deliverable

Write to `docs/orchestrate/streaming-v2/04-impl-3g-write-render-diagnosis.md`:
the staged observations with runtime values, where the data flow breaks, the
hypothesis the observed delta supports, the fix (if applied) or the routed
diagnosis (if deep), verbatim verification output, and a
`## Side notes / observations / complaints` section. Tick the README phase
checklist. Do not commit — the orchestrator commits.

If a write fails, re-dispatch is the fix — do not return doc content as text.
