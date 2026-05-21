# Phase 3f brief — bounded per-pick GPU readback for streaming mouse-pick

This is a significant task in computer graphics — be vigilant; verify every
`file:line` reference with Read/Grep before citing or relying on it.

## The capability to build (user-authorized, net-new)

The streaming editor mouse-pick must resolve a hit voxel over **un-edited**
streaming terrain. Today it cannot: under `GridPreset::ProceduralStreaming` the
GPU producer generates terrain but the CPU mirror (`chunks_cpu`/`blocks_cpu`/
`voxels_cpu`) stays empty for un-edited terrain, so `WorldData::ray_traversal`
(the CPU pick) returns `None`. The `--streaming-mouse-pick` e2e gate FAILs ×3
deterministically as a result.

The previous streaming-v2 phases "solved" this with a `WorldDataSnapshot`
resource fed by a per-admission GPU→CPU readback of the whole world buffer
(~1.5 GiB/cycle) — a 1-2 orders-of-magnitude perf-budget violation, deleted in
Phase 3e (`04-impl-3e-port-as-is.md`).

**Build the budget-respecting version instead:** a *bounded* per-pick readback.
A mouse-pick is one ray for one cursor pixel; the data that must cross GPU→CPU
is one hit, not one world. The transfer must be bytes/KiB-class, per-pick (not
per-frame, not per-admission). No GiB-class transfer. See `CLAUDE.md` →
"Performance budgets".

## Observe before you design (binding — `CLAUDE.md` global rule "No speculative delegation")

Do NOT design the readback before establishing what the GPU pipeline already
exposes. Investigate, with Read/Grep against current HEAD:

1. How the GPU renderer computes per-pixel first-hit data. Start at
   `crates/bevy_naadf/src/assets/shaders/naadf_first_hit.wgsl` and
   `ray_tracing.wgsl` — `RayResult.voxel_pos` is written somewhere; find where,
   and whether any pass persists it to a buffer/texture the CPU could read.
2. Whether any GPU→CPU pick/depth/G-buffer readback infrastructure already
   exists (search `readback`, `map_async`, `Buffer`, depth, gbuffer). The W5
   `.vox` path has `CpuMirrorReadback` in `render/construction/readback.rs` —
   study its cross-frame `map_async` state-machine pattern; the bounded pick
   readback should follow the same Bevy-idiomatic shape, just scoped to one
   pixel/one hit.
3. The CPU pick path you are augmenting: `editor::pick_and_dispatch_brush`
   (`editor/mod.rs:159`) and `WorldData::ray_traversal` (`world/data.rs`). The
   `--streaming-mouse-pick` gate (`e2e/streaming_mouse_pick.rs`) drives a
   synthetic cursor at the framebuffer centre through `pick_and_dispatch_brush`.
4. Prior thinking (treat as journal, NOT canon — verify every load-bearing
   claim against code or a paper before acting on it): OLD worktree
   `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/`
   — `streaming-edit-w2/03-design.md` § 12 side-notes name "the real fix" for
   this gap; `streaming-edit-mousepaint/` is the (paused) follow-up that was
   meant to close it. Read for what was considered; do not inherit conclusions.

The design follows from what you find. Do not present an A/B/C framework — pick
the budget-respecting shape that fits the existing pipeline and justify it.

## Implement + wire

- Implement the bounded readback.
- Wire it so `pick_and_dispatch_brush` resolves a hit over un-edited streaming
  terrain. Non-streaming picks keep using the CPU `ray_traversal` (the CPU
  mirror IS populated there — do not regress that path).
- The brush then fires at the resolved hit through the Phase-3e
  `streaming_chunk_index` WRITE path (already in place).

## Verification (binding — `CLAUDE.md` → "Verification discipline")

- `cargo build --workspace` — clean.
- `cargo test --workspace --lib` — all pass; add unit coverage for the readback
  primitive where it can be tested without a GPU.
- `cargo run --bin e2e_render -- baseline` — PASS, region means non-degenerate.
- `cargo run --bin e2e_render -- --oasis-edit-visual` — PASS (non-streaming).
- `cargo run --bin e2e_render -- --streaming-mouse-pick` ×3 — report verbatim.
  The goal is FULL PASS ×3 deterministic (both the analytical `hover_hit +
  brush_fired` clause AND the framebuffer rect-Δ clause). If the analytical
  clause passes but the framebuffer clause does not, that isolates a
  remaining WRITE-path issue — report it precisely, do not edit the gate.
- Perf budget: the `--streaming-mouse-pick` run emits `perf-obs:` lines. Confirm
  no GiB-class readback was reintroduced — cold-start must stay free of the
  1.4-1.7 s/frame hitches; steady-state `dt_p50` ≈ 4.2-4.5 ms. Report the
  verbatim numbers.
- Wrap each `cargo run` in `timeout 200s`. Never run `cargo run --bin bevy-naadf`.

## Deliverable

Write the impl log to
`docs/orchestrate/streaming-v2/04-impl-3f-bounded-pick-readback.md`: the
investigation findings (what the GPU exposes), the chosen readback design + why
it fits the budget, files modified with LOC deltas, verbatim verification
output, the `--streaming-mouse-pick` ×3 result + perf-obs numbers, and a
`## Side notes / observations / complaints` section. Tick the README phase
checklist. Do not commit — the orchestrator commits.

If a write fails, re-dispatch is the fix — do not return doc content as text.
