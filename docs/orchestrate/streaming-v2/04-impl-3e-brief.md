# Phase 3e brief — port-as-is replacement of the snapshot/readback WRITE+READ path

This is a significant task in computer graphics — be vigilant; verify every
`file:line` reference with Read/Grep before citing or relying on it.

## Task

The streaming-v2 orchestration's Phase 2 invented a `WorldDataSnapshot` resource
(Option A/B/C framework) and Phases 3c-tail-C / 3d wired a per-admission GPU→CPU
readback to populate it. That readback lands ~1.5 GiB/cycle and drops cold-start
to ~1 fps — a 1-2 orders-of-magnitude violation of the project performance
budgets (`CLAUDE.md` → "Performance budgets": ≤ 4.17 ms/frame steady-state,
~1 GB total VRAM, no GiB-class per-frame readbacks).

A known-working bevy-naadf solution to the same streaming WRITE/READ-path
problem already exists, fully designed and landed, on the OLD branch
`feat/streaming-world`. Per `CLAUDE.md` → "Port-as-is discipline": **port that
solution as-is.** Do not redesign. Do not invent. The OLD branch IS the spec.

## Port-as-is source (read these first, end to end)

OLD worktree (read-only): `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`

1. `docs/orchestrate/streaming-edit-w2/03-design.md` — the design: CPU-side
   `streaming_chunk_index` spatial-address resolver; `set_voxels_batch` /
   `set_chunks_uniform_batch` / `set_voxel` / `set_voxels_batch_oracle` /
   `ray_traversal` / `process_edit_batch` migrated to slot-major spatial
   addressing; the CPU mirror (`chunks_cpu`/`blocks_cpu`/`voxels_cpu`) treated
   as a lazily-grown, vestigial-under-streaming buffer written/read at spatial
   offsets; **zero per-admission readback**.
2. `docs/orchestrate/streaming-edit-w2/05-impl-fix.md` — the impl log: items
   1-15 + the 2 defensive bounds fixes, each with the OLD-branch post-fix
   `file:line`. This is the canonical list of the changes that landed.
3. The OLD-branch *current file contents* of every file named in 05-impl-fix.md
   §1 — those are the canonical post-fix shapes. Read them directly; port their
   semantics onto the NEW branch.

## What to remove from the NEW branch (`feat/streaming-v2`, the worktree you run in)

The snapshot-resource + per-admission-readback framework is the speculative
redesign that must be deleted:

- `crates/bevy_naadf/src/streaming/snapshot.rs` — the entire `WorldDataSnapshot`
  resource (Phase 3b/3c-tail-C invention). Delete the file + its `mod` + re-export.
- `render/construction/readback.rs::StreamingSnapshotReadback` — the per-admission
  GPU→CPU readback state machine (3c-tail-C). Delete it. Keep `CpuMirrorReadback`
  (the legacy W5 `.vox` install path readback) untouched.
- `ConstructionGpu::streaming_snapshot_readback` field + its `prepare`/extract
  wiring.
- The snapshot population/eviction systems in `streaming/mod.rs` (3c-tail-C
  `StreamingPlugin::build` arms wired into `ExtractSchedule`).
- Every `Option<&WorldDataSnapshot>` parameter on `WorldData` methods and the
  callers threading it. These are replaced by the OLD branch's
  `Option<&crate::streaming::Residency>` parameter that feeds `streaming_chunk_index`.

Keep: `streaming/chunk_index.rs` (already present, byte-identical to OLD),
`streaming/noise_dispatch.rs` and the GPU noise producer pipeline (separate
concern — the noise dispatch is not the readback), and the rest of the
`streaming/*` module.

## Definition of done — port-as-is parity

After the port, the NEW branch's WRITE/READ-path semantics match OLD branch
post-`streaming-edit-w2`-impl-fix: `streaming_chunk_index`-resolved spatial
pointers everywhere, `Residency`-threaded brushes/editor/ray_traversal, no
snapshot resource, no per-admission readback. Cross-check the migrated function
shapes against the OLD-branch files directly — they should be structurally
the same code.

## Verification (binding — `CLAUDE.md` → "Verification discipline")

- `cargo build --workspace` — clean.
- `cargo test --workspace --lib` — all pass. Port the OLD-branch unit tests
  that 05-impl-fix.md added (the `chunk_index` SSoT tests, the W2
  spatial-address probe). If a NEW-branch test asserted snapshot behaviour,
  it dies with the snapshot — delete it, noting it in the impl log.
- `cargo run --bin e2e_render -- baseline` — PASS, bit-identical region means.
- `cargo run --bin e2e_render -- --oasis-edit-visual` — PASS (non-streaming path;
  the brush callers forward `None` for residency per OLD impl-fix).
- `cargo run --bin e2e_render -- --streaming-mouse-pick` ×3 — run it and report
  the verbatim result. **Do NOT edit the gate code to make it pass.** The
  port-as-is mandate restores OLD's solution including its known limitations;
  if the gate regresses from FULL PASS, that is a faithful-port outcome to
  report, not a bug to paper over. Wrap each `cargo run` in `timeout 180s`.
- Confirm the perf budget: the `--streaming-mouse-pick` run emits `perf-obs:`
  lines (the 3d-tail `observe_streaming_perf` system). Scrape `dt_p50` /
  `dt_p99` / `dt_max` during cold-start. With the readback removed, cold-start
  should no longer show 1.4-1.7 s/frame hitches. Report the verbatim numbers.
- Never run `cargo run --bin bevy-naadf` as verification.

## Deliverable

Write the impl log to `docs/orchestrate/streaming-v2/04-impl-3e-port-as-is.md`:
files modified (with LOC delta), the OLD-branch source each change was ported
from, verbatim verification output, the `--streaming-mouse-pick` post-port
state + perf-obs numbers, and a `## Side notes / observations / complaints`
section. Tick the README phase checklist. Do not commit — the orchestrator commits.

If a write fails, re-dispatch is the fix — do not return doc content as text.
