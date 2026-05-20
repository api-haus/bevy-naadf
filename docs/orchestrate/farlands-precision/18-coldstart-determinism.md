# Farlands-precision Phase 18 — cold-start determinism investigation

Pinned to HEAD `721c8b2` (`checkpoint: palette voxel coloring + post-palette
SSIM 5/10 (pre-coldstart-fix)`). Worktree
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`.

Read-only diagnostic. No source edits in this dispatch.

## User question recap (2026-05-20)

> difference among cold-starts - is it truly a cold start? is the noise not
> seeded? how can it produce variability on same seed/ same position/ same
> angle if those are truly cold starts?
>
> dist-50000 - weird one - possibly a contamination issue of same order?
>
> this needs to be investigated, cold-start-discrepancy first - its
> load-bearing

Empirical signal: the four `01-spawn-initial.png` captures (each at the
SAME spawn camera pose, before teleport-far) differ. dist-50000 shows
half-noise on the right half (effectively zero structural similarity vs.
the other three at SSIM 0.017–0.020); dist-500000 / dist-5000000 /
dist-50000000 are mutually consistent at SSIM ~0.92 (TAA jitter, not
residency drift).

## Q1 — Are these four "01-spawn-initial" captures supposed to be true cold-starts?

**NO. Only dist-50000's capture is a true cold-start; dist-500000+ inherit
warm post-walkback residency state.**

Code-grounded explanation:

1. `Residency::empty(args.max_segments_per_frame)` is `commands.insert_resource`'d
   exactly ONCE during world install at
   `crates/bevy_naadf/src/voxel/grid.rs:206`. That is the only production
   construction site (the others are in tests/e2e — line 945, 959, 973, 999
   of `streaming_window.rs`, plus the composition-test stubs). The
   resource lives for the lifetime of the `App` and is NEVER replaced
   between distance runs.

2. The gate state machine's `AdvanceDistance` arm re-enters
   `FarlandsSubPhase::InitialWarmup` for each subsequent distance at
   `crates/bevy_naadf/src/e2e/farlands_walkback.rs:735` — but the arm only
   resets gate-local counters (`distance_idx += 1`, `sub_ticks = 0`,
   `settle_stable_ticks = 0`). It does NOT touch `Residency`, does NOT
   touch `Residency::dispatched_once`, does NOT touch
   `Residency::window` (the `WindowedSlotMap`), does NOT touch the
   cross-world `PENDING_ADMISSIONS` / `PENDING_CLEAR_ON_BIND_SLOTS` /
   `PENDING_DISPATCHED_ONCE_SLOTS` queues, and does NOT touch the TAA
   history. Verified at `farlands_walkback.rs:719-738`:

   ```
   FarlandsSubPhase::AdvanceDistance => {
       state.distance_idx += 1;
       if state.distance_idx >= FARLANDS_DISTANCES.len() {
           state.sub_phase = FarlandsSubPhase::AllDone;
       } else {
           // ... (long Phase-12 comment) ...
           state.sub_phase = FarlandsSubPhase::InitialWarmup;
       }
       state.sub_ticks = 0;
       state.settle_stable_ticks = 0;
   }
   ```

3. `InitialWarmup`'s re-entry behaviour at
   `farlands_walkback.rs:478-510` is a settle-WAIT, not a state-RESET. It
   polls `settle_predicate_holds()` and exits when the predicate has held
   for `FARLANDS_SETTLE_STABLE_TICKS = 4` consecutive ticks. The predicate
   at lines 464-471 is:

   ```rust
   diag.camera_window_segments_unfulfilled == 0
       && res.admissions_this_frame.is_empty()
       && pending_admissions_count() == 0
       && pending_dispatch_ack_count() == 0
   ```

   After dist-50000's `SettleAtSpawnBack` exits (which itself required the
   same predicate to hold), the residency is by construction in a
   fully-settled state: every camera-window segment bound + dispatched, no
   admissions queue, no ACK queue. The next distance's `InitialWarmup`
   re-entry observes the predicate holding immediately and exits in exactly
   4 stable ticks. No re-fill, no re-dispatch, no state reset.

4. Therefore:
   - **dist-50000's `01-spawn-initial`** captures the residency state
     produced by the FIRST-EVER `InitialWarmup` after app startup. That
     warmup ran from `state.initialised = true`
     (`farlands_walkback.rs:441-451`) on tick ~0 against a brand-new
     `Residency::empty(...)`, against an unprimed TAA history, and against
     11+ render-side resources still being lazily-built (pipelines,
     `WorldGpu`, bind groups, params buffers — `mod.rs:3128-3175`).
   - **dist-500000 / dist-5000000 / dist-50000000's `01-spawn-initial`**
     each capture the residency state left behind by the PRIOR distance's
     `SettleAtSpawnBack` — i.e., a fully-warmed steady-state residency
     whose chunks_buffer contents have been re-dispatched after teleport
     +N and teleport-back. That state is the SAME for all three (no
     teleport-back leaves it different from spawn-initial steady state),
     hence the SSIM-0.92 cluster.

The user's intuition ("if these are truly cold-starts they should be
identical") is correct in spirit but the gate does not actually produce
four cold-starts — it produces ONE cold-start (dist-50000/01) and three
warm captures.

## Q2 — Is the noise deterministic?

**YES. The noise is a pure function of `(seed, frequency, octaves, lacunarity, gain, world_x, world_y, world_z)`.**

Code-grounded proof:

1. Seed source: `NoiseChunkSource::from_seed(seed)` at
   `crates/bevy_naadf/src/streaming/chunk_source.rs:99-103` sets
   `state.seed = seed` from the constructor arg only. The seed flows from
   `AppArgs.noise_seed` (default 1337 per `lib.rs`); no time / RNG /
   process-entropy injection. The streaming-world install log at the head
   of every gate run confirms `seed=1337` for all four distances.

2. `default_simple_terrain_state()` at
   `crates/bevy_naadf/src/streaming/chunk_source.rs:115-127` builds the
   FnlState via `fnl_create_state(1337)` (initial value clobbered by
   `from_seed`) with constant `noise_type = OPEN_SIMPLEX2`,
   `fractal_type = FBM`, `octaves = 4`, `lacunarity = 2.0`, `gain = 0.5`,
   `frequency = 0.02`. All compile-time constants.

3. `noise_terrain.wgsl::classify_voxel` at
   `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:112-145` is a
   pure function of `(params.state, params.seg_post_xform_*,
   local_offset_*, world_y_i, params.sea_level,
   params.terrain_amplitude, params.terrain_voxel_type_id)`. There is NO
   frame counter, NO dispatch counter, NO per-invocation RNG, NO
   `@builtin(global_invocation_id)`-derived randomness. The
   `fnl_gen_fractal_fbm_3d` call at line 134-139 is a recursive
   octave-summation over `fnl_single_*_3d` primitives, all of which hash
   on the int-floor of their float input (verified in `00-reuse-audit.md`).

4. `noise_dispatch.rs::build_noise_terrain_params` (constructor at
   `crates/bevy_naadf/src/streaming/noise_dispatch.rs:737` — referenced from
   the design log) builds `seg_post_xform_*` from `seg_origin_v` and
   `noise_state` in `f64`, so the precision fix removes the i32→f32 cast
   error at the seg-origin contribution. The producer writes
   `noise_params` directly to the uniform at `mod.rs:3294-3298` with
   no frame index, no counter.

5. The `frame_index: 0` field at `mod.rs:3344` is a hard-coded zero in
   `GpuConstructionParams` — used by `chunk_calc` / `bounds_calc`, not by
   `noise_terrain`.

Net: two captures at the same camera pose with the same `(seed, frequency,
octaves)` and the same admitted-segment set MUST produce byte-identical
noise samples per voxel. Any visible drift between two such captures is
NOT noise non-determinism — it must come from a difference in the SET of
chunks the renderer sees (residency state) or from per-pixel post-process
state (TAA history, GI cache).

## Q3 — Is dist-50000 a true cold-start or contaminated?

**The dist-50000/01 capture is a true cold-start, AND the "right half noise
field" is rendered against chunks_buffer slots that are NOT
chunk_calc-current — slots whose indirection table is bound but whose
GPU dispatch has not yet completed, so the renderer reads stale
(zero-cleared) `chunks_buffer` content as "uniform-empty" and skips
through, picking up palette colours at coords where the DDA terminates.**

Three candidate causes I distinguished by reading the rendering path:

1. **Unfilled chunks (residency hasn't admitted them).** Ruled OUT.
   `streaming_chunk_load(chunk_pos)` at
   `crates/bevy_naadf/src/assets/shaders/world_data.wgsl:230-236` returns
   `vec2<u32>(0u, 0u)` for `slot == 0xFFFFFFFFu` (unbound). The renderer
   then descends into "uniform empty" semantic — same code path it'd take
   for an EMPTY chunk. The ray would step through such regions as sky,
   not as a palette-coloured noise field.

2. **Admitted but undispatched chunks (residency admitted them;
   chunk_calc didn't finish).** This is the LOAD-BEARING cause. The
   render-world `clear_streaming_bound_slots` system zeroes the slot's
   chunks_buffer region on bind (Phase 2.12, see
   `clear_on_bind_queue` at `residency.rs:104-129`). If chunk_calc hasn't
   completed for that slot, the chunks_buffer content is zeros →
   `chunk_texel == (0u, 0u)` → "uniform empty" → ray skips. BUT once
   chunk_calc DOES write `chunks[idx] = vec2<u32>(state, 0u)` (per the
   comment at `mod.rs:3390-3393`), the `state` payload's high bit
   (bit 31 = "mixed" flag) drives the renderer to descend into the
   blocks/voxels buffer at offsets that haven't been written yet — those
   read garbage / stale data from prior life, which the DDA terminates
   on at arbitrary positions. Palette hash of those terminating positions
   produces the colourful noise pattern visible in the right half.

3. **Dispatched but rendered in a transitional pipeline state.** Ruled
   OUT as the primary. The producer's 11 early-return guards at
   `mod.rs:3128-3175` (WorldGpu, pipeline, bind group, params buffers)
   all return BEFORE the pop, so a transitional frame doesn't mid-
   dispatch — it skips entirely. The `PENDING_ADMISSIONS` queue retains
   its entries for the next ready frame.

The "right half" asymmetry is consistent with cause #2 plus the
admission-order policy: `process_pending_admissions` sorts candidates by
camera-distance-squared (`residency.rs:783-793`). Camera looks +X (from
`pin_farlands_camera:344-349`, look-target is at `world_pos.x + 100`).
The camera-distance sort admits the segments BEHIND the camera (-X) and
to the sides first because the camera is at the centre of the +X-leading
window (`target_origin_for_camera_seg` centres the window on the camera
segment). Camera-near segments to the LEFT (-X) and CENTRE fully dispatch
within ~1800 ticks; far +X segments (the ones visible in the right half
of the frame) are at higher dsq AND further along the admission queue.
At 4 admissions/frame, 512 segments cold-start in ~128 main frames, so
1800 ticks SHOULD be sufficient — BUT the `PENDING_ADMISSIONS` queue's
F1 effective throughput is `cap × render_freq`, and the producer has 11
early-return guards that fire repeatedly during the first ~30-60 frames
while pipelines compile / `WorldGpu` allocates / bind groups build. Once
the producer is ready, the queue can have accumulated 4×N entries for
some N main frames — but each main frame the queue dedups idempotently
to 4, so the queue effectively never grows past `cap`. The render-side
pop is the rate-limiter, and on a cold-start the first ~30-60 ready
frames are when the producer catches up.

The visible "half-finished" state in dist-50000/01 is the residency
having admitted (indirection-bound + dispatched) the camera-near +
camera-behind segments but NOT the camera-far +X segments yet. The
"noise field" appearance is the renderer reading partially-written
chunks_buffer slots whose chunk_calc kernel completed (writing the
`chunks[idx]` u32 with a non-zero `mixed` bit) but whose blocks /
voxels buffers downstream of chunk_calc may still be mid-flight. **More
specifically**: chunk_calc writes `chunks[idx] = vec2<u32>(state, 0u)`
where `state` may have bit 31 set (mixed) pointing into `blocks` at an
offset `(state & 0x3FFFFFFFu)`. If those blocks haven't been
voxel-bounds-dispatched yet (Phase 2.10 — per-segment dispatch fires in
the same encoder, so this is hopefully atomic per-segment; but `voxels`
buffer dispatch is the SECOND pass and the `blocks` second-level
AADFs from `compute_block_bounds` are the FOURTH pass — `mod.rs:3414-3427`),
the renderer descending into them sees stale data and terminates
arbitrarily.

The "right-half noise field" is therefore best understood as: chunks_buffer
slots that have completed noise_terrain + chunk_calc + voxel_bounds but
have NOT YET completed block_bounds (the 4th per-segment pass), OR
slots whose entire 4-pass per-segment dispatch hasn't fired at all
because the queue is still draining. The palette hash colourises
whatever absolute voxel coord the ray terminates at — those coords are
real (from `RayResult.voxel_pos`), so the palette function returns
deterministic colours per coord. What makes them appear "noisy" is that
adjacent rays terminate at vastly-different coords because the AADF
skip-distance information is garbage.

## Q4 — Cross-distance contamination shape

**Contamination shape: dist-500000 / dist-5000000 / dist-50000000 each
inherit the residency state from the PREVIOUS distance's
`SettleAtSpawnBack` — they are NOT cold-starts, they are warm captures of
a steady-state-from-walkback residency. dist-50000 is the ONLY actual
cold-start in the sweep.**

Walk through residency state at each distance run's `01-spawn-initial`
capture point:

1. **dist-50000 (first distance)**: app just started. `Residency::empty(...)`
   inserted at `voxel/grid.rs:206`. Tick 0: `state.initialised = true`
   (`farlands_walkback.rs:441`). Tick 1-N: `InitialWarmup` polls
   settle predicate. Residency goes through:
   - First `residency_driver` tick: origin shifts from `(0,0,0)` to
     centre on camera segment `(8,1,8)` → 512 admissions queued.
   - Subsequent ticks: `process_pending_admissions` picks 4
     camera-nearest per frame; pushed to `PENDING_ADMISSIONS`.
   - Producer's first ~30-60 frames fire early-return guards (Phase
     2.13 cold-start gap diagnosed at `03r`).
   - Producer warms up; dispatches 4/frame; ACKs fold back over the
     next ~128-ish render frames.
   - At some point during this 1800-tick warmup, the settle predicate
     fires for 4 consecutive ticks AND warmup exits → `SettleAtSpawn`.
   - `SettleAtSpawn` finds predicate already true (or budget elapses) →
     `ShootSpawnInitial`.

   **The capture lands at the predicate-true moment, but the predicate
   only requires `unfulfilled == 0` (all bound segments are
   `dispatched_once`) plus the cross-world queues being empty. It does
   NOT require all chunk_calc / voxel_bounds / block_bounds passes to
   have visibly converged.** The `dispatched_once` set is populated by
   `apply_dispatch_acks` draining `PENDING_DISPATCHED_ONCE_SLOTS`
   (`noise_dispatch.rs:466-467, residency.rs:828-836 region`). The ACK
   is pushed post-`submit` but the producer's per-segment encoder
   submits ALL FOUR passes (noise → chunk_calc → voxel_bounds →
   block_bounds at `mod.rs:3414-3427` per the Phase 2.10 layout) as
   a single submit, so the ACK fires after all four passes are queued.
   GPU completion is asynchronous — the ACK reflects "I queued the
   work" not "GPU finished the work". In dist-50000's cold-start, the
   GPU still has 128×4 passes' worth of work in-flight; the CPU-side
   settle predicate is happy but the GPU framebuffer reflects an
   in-flight state.

2. **dist-50000 TeleportFar (+50000 voxels along +X)**: 50000/16 = 3125
   segments. Far exceeds the 16x2x16 window. Residency origin shifts
   to centre on the new camera segment. ALL 512 slots evict and
   re-admit. `SettleAtFar` waits up to 1800 ticks for settle predicate.

3. **dist-50000 TeleportBack (spawn)**: same — 512 evictions + 512
   re-admissions. `SettleAtSpawnBack` waits up to 1800 ticks. BY THIS
   POINT the GPU has had ~3×1800 = 5400 ticks total runtime. Pipeline
   compile has long-since completed (typically ~30-60 frames per Bevy's
   lazy pipeline cache). All 11 producer early-return guards have
   closed. Each per-segment encoder fires immediately on pop. Dispatch
   ACKs land within 1 main frame. The residency reaches genuine
   steady-state — chunks_buffer is fully chunk_calc-current, voxel and
   block bounds chains have converged, TAA history has converged.

4. **`AdvanceDistance` → `InitialWarmup` for dist-500000**: gate state
   resets per-distance counters but NOTHING ELSE. The residency state
   from step 3 carries over verbatim. `InitialWarmup`'s settle predicate
   immediately holds; 4 stable ticks elapse; exit to `SettleAtSpawn`;
   exit immediately; `ShootSpawnInitial`. **The capture lands on the
   fully-warm residency state inherited from dist-50000's
   `SettleAtSpawnBack`.**

5. **dist-5000000 and dist-50000000 `01-spawn-initial`**: same as step
   4. Each inherits the prior distance's `SettleAtSpawnBack` residency.
   The teleport+walkback to 500K, 5M, 50M each fully re-dispatches the
   residency, so by the time the next distance starts, the residency is
   again at fully-warm steady-state. The three resulting `01-spawn-initial`
   captures are mutually consistent (modulo TAA jitter from the teleport
   transitions).

THIS IS WHY the user's intuition is partially correct and partially
misdirected: **the noise IS deterministic**, the camera pose IS
identical, but the residency state at capture time is materially
different between dist-50000/01 (cold-from-fresh-empty) and dist-500000+/01
(warm-from-prior-walkback). The contamination is: the gate's
`InitialWarmup` re-entry per Q7 design does NOT actually achieve a
cold-start — it achieves a settle-WAIT against an already-warm state.

The dist-50000/01 capture is the only TRUE cold-start in the sweep, and
its "half-noise" appearance is the GPU work being in-flight at the
moment the CPU-side settle predicate declares "done". The predicate is
analytically correct given its inputs (no unfulfilled segments, no
pending admissions, no pending ACKs) — but its inputs measure CPU-side
bookkeeping, not GPU-completion or chunks_buffer fully-converged state.

## Q5 — Specific code-site

**`crates/bevy_naadf/src/e2e/farlands_walkback.rs:719-738` (the
`AdvanceDistance` arm) is the contamination site.** It transitions to
`InitialWarmup` (line 735) but does NOT reset any of the load-bearing
state surfaces that would force the next distance to genuinely re-enter
a cold-start residency:

- `Residency::dispatched_once` (`crates/bevy_naadf/src/streaming/residency.rs:103`) — not reset.
- `Residency::window` (the `WindowedSlotMap` indirection table + generations + free pool) — not reset.
- `Residency::clear_on_bind_queue` (residency.rs:129) — not reset.
- `Residency::last_camera_seg` (residency.rs:95) — not reset; carries the prior distance's last segment.
- `PENDING_ADMISSIONS` (`noise_dispatch.rs:506`) — not flushed.
- `PENDING_CLEAR_ON_BIND_SLOTS` (`noise_dispatch.rs:416`) — not flushed.
- `PENDING_DISPATCHED_ONCE_SLOTS` (`noise_dispatch.rs:466`) — not flushed.
- The render-world `chunks_buffer` GPU memory — not zeroed.
- TAA history accumulator — not invalidated.
- GI cache / accumulator — not invalidated.

A secondary site that COULD be relevant if the fix shape goes a different
direction: **`crates/bevy_naadf/src/e2e/farlands_walkback.rs:464-471`
(the `settle_predicate_holds` closure)** — the predicate is analytically
correct for "no work pending on the CPU side" but does not include any
GPU-completion proof. If the chosen fix is "force the dist-50000/01
capture to land on a GPU-fully-converged state instead of just a
CPU-bookkeeping-converged state", this is the site to widen the
predicate (e.g., require the residency's `cold_start_complete` flag AND
the bounds chain to have visibly converged for N frames, OR require the
GPU to have idled for N frames after the last `submit`).

## Recommended fix shape (one phrase, no code)

**Make each `InitialWarmup` re-entry a TRUE residency cold-start: in the
`AdvanceDistance → InitialWarmup` transition, replace `Residency` with a
fresh `Residency::empty(args.max_segments_per_frame)`, flush all three
cross-world `PENDING_*` Mutex queues, and re-issue the per-slot
`clear_buffer` against the entire `chunks_buffer` so each distance's
`01-spawn-initial` is a genuine fresh-empty cold-start — then all four
captures will share the SAME warmup race (against the same GPU
pipeline-compile / WorldGpu-allocate / bind-group-build cadence) and
either all four will show the "in-flight noise field" pattern OR
`FARLANDS_WARMUP_TICKS = 1800` is too short for the cold-start to
converge on the GPU side and the budget needs to grow until all four
show the converged state.**

(The orchestrator's fix dispatch chooses between the two — if 1800 ticks
suffice given a true reset, all four will be consistent at ~SSIM-0.92;
if 1800 ticks DON'T suffice, all four will be consistent at ~SSIM-0.02
and the budget needs to grow, OR the predicate needs to additionally
gate on GPU-completion proof beyond the CPU-side `unfulfilled == 0`.)

## Out-of-scope confirmations

The prior diagnostics in `16-palette-recalibration.md` got the
following wrong; pin specifically:

1. **`16-palette-recalibration.md:264-265`** claims: "subsequent
   distances re-enter `InitialWarmup` per Q7 design but exit in 4 stable
   ticks because residency is already settled". TRUE that they exit in
   4 stable ticks, but the framing "because residency is already
   settled" obscures the load-bearing fact that **"already settled"
   means "warmed up from the prior distance's walkback"**, NOT "cold-
   start from fresh-empty residency". The Q7 design only changed which
   sub-phase is re-entered (`InitialWarmup` vs `SettleAtSpawn`); it did
   not address the underlying issue that `InitialWarmup` itself does
   not reset residency state. Per `12b-architecture-v2-revised.md`
   § Q7 + § F7, F7's "reviewer approved as-is" rests on the implicit
   assumption that `InitialWarmup`'s re-entry is meaningfully different
   from `SettleAtSpawn`'s re-entry — but in practice both are
   settle-waits against the already-settled state inherited from the
   prior `SettleAtSpawnBack`. The one-token edit at
   `farlands_walkback.rs:735` ships a no-op semantic.

2. **`16-palette-recalibration.md:268-269`** claims dist-50000/01 has a
   "noise field where residency hasn't filled yet" on the right half —
   correct EMPIRICALLY (the visible artefact IS in the residency layer)
   but the framing "hasn't filled yet" implies residency is the
   bottleneck. The diagnostic in Q3 here distinguishes "unfilled" from
   "admitted-but-mid-dispatch": the visible noise field is the LATTER.
   Residency-side `unfulfilled = 0` predicate holds; the bottleneck is
   GPU-side dispatch convergence (chunks_buffer not yet fully
   chunk_calc-written + downstream bounds chains not yet converged for
   the camera-far +X segments). Distinguishing these matters for the
   fix dispatch: extending `FARLANDS_WARMUP_TICKS` from 1800 to (say)
   3600 would help IF AND ONLY IF the producer's early-return guard
   storm during the first 30-60 frames is the bottleneck; if the
   bottleneck is purely "ACKs arrive before GPU completion", a longer
   budget wouldn't help, but a GPU-completion-gated predicate would.

3. **`16-palette-recalibration.md:280-282`** notes the gate flagged
   dist-50000 row as failing "until either (a) the gate runs an extended
   warmup, or (b) the SSIM threshold for the first-distance row is
   excluded from hard-required". This investigation establishes that
   (a) and (b) are not the only options — option (c) **make every
   distance a true cold-start by resetting Residency on
   `AdvanceDistance`** lifts the asymmetry directly. Whether the
   resulting four captures converge to SSIM-0.92 (all four "warm")
   or SSIM-0.02 (all four "in-flight cold-start") then tells the next
   diagnostic which secondary fix to apply (budget extension or
   predicate widening).

4. **`15-impl-v2.md:264-274`** describes the iteration-1 widening of
   `settle_predicate_holds` to also gate on
   `pending_admissions_count() == 0` and
   `pending_dispatch_ack_count() == 0`. That extension is correct AS FAR
   AS IT GOES (it closes the v2 race where `admissions_this_frame.is_empty()`
   held trivially), but it still does not gate on GPU-completion. The
   dist-50000/01 capture lands when both queues are 0 — but the GPU
   work for the most-recently-submitted entries may still be in-flight.

## Files-not-modified statement

No source files were modified by this investigation. The deliverable
written to disk is `docs/orchestrate/farlands-precision/18-coldstart-determinism.md`
(this file). All claims are backed by `Read`/`Grep` of pre-existing
source.
