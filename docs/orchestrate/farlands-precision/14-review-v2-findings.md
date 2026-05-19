# Farlands-precision Phase 12 — v2 architecture fresh-eyes review

Independent verification of `12-architecture-v2.md` against the success
criteria in `13-review-v2.md`. Reviewer had no access to v1/diagnosis docs;
all citations are verified against the source.

## Verdict (2026-05-19)

**FAIL.**

The v2 design as written does **not** close the bug it sets out to fix. The
chosen data-flow shape — `extract_streaming_state` drains
`Residency::admissions_this_frame` once per render frame into the new
cross-world queue — leaves the load-bearing problem (only ONE main-frame's
admissions reach the render world per extract) intact. The architect's own
race walk in Q4 confirms this on step 4 ("The earlier 99 identical pushes
from main frames N through N+98 never reach the queue because main world
overwrote its own Vec each PreUpdate. The queue ends up with a single
entry, not 100."). With main running 2× render and `max_segments_per_frame
= 4`, the per-extract drain still sees 4 entries, the queue holds 4, the
producer pops 4 — exactly the v1 throughput. The architect's claim that
"the fix matters only when the cadences diverge" is asserted but never
demonstrated.

A correct fix likely needs the drain to fire from a MAIN-WORLD post-PreUpdate
system that pushes to the queue every main frame (BEFORE the next PreUpdate's
`admissions.clear()` wipes it), not from the render-world ExtractSchedule.
That, OR removing the main-side cap so multiple slot batches accumulate per
main frame, are the two shapes that genuinely break the cadence dependency.

Two secondary findings (Q5 simulation infidelity, `HashMap::new()` const-ness)
also need correction. Q6's generation-race walk and Q7's gate-side change
are correct as proposed.

## Findings

### F1 — high — the chosen drain site does not close the rate gap

- **Design file:line**: `12-architecture-v2.md` § "Load-bearing data-flow
  change" / "Detailed touch list" item 1 (drain placed inside
  `extract_streaming_state` at line 618-641) + Q4 step 4.
- **Code-grounded reason**:
  - `extract_streaming_state` runs once per **render-app** frame (it's
    registered in `ExtractSchedule` per `streaming/mod.rs:52-61` re-exports
    and the production wiring). The drain therefore fires once per render
    frame, regardless of how many main frames occurred since the previous
    extract.
  - `residency.admissions_this_frame.clear()` at `residency.rs:529` fires
    on every main-world `PreUpdate`. Any main frame N's admissions are
    wiped by main frame N+1's PreUpdate before the next render frame
    extract observes the Vec.
  - Therefore, between two render extracts, only the LATEST main frame's
    admissions reach the new queue. With `max_segments_per_frame = 4`
    (`residency.rs:90`, `cli.rs:124-125`), that's at most 4 entries per
    extract. The architect's own Q4 step 4 confirms this verbatim.
  - In the steady-state walkback scenario (the bug under repair), main
    frames between extracts produce **identical** admissions Vecs:
    `process_pending_admissions` deterministically picks the 4 camera-
    closest unfulfilled slots from `iter_bound().filter(!dispatched_once)`,
    and between two main frames with no intervening render dispatch, the
    state is identical → same 4 slots picked.
  - Net dispatch rate post-v2 = 4 admissions per render frame = same as v1.
    Success criterion #1 ("uncapped by the main/render cadence ratio")
    is **not** met.
- **Recommended amendment**: move the drain into a main-world system that
  pushes to the cross-world queue immediately AFTER
  `process_pending_admissions` populates `admissions_this_frame`, every
  main frame — for example a new `Update`/`PostUpdate` system, or directly
  at the tail of `residency_driver` itself. The render-world side stays
  unchanged (still pops up to `cap` per render frame). The queue then
  genuinely accumulates across multiple main frames; render frame extract
  is no longer involved in the producer-side data flow.
  Alternatively (per the brief's Q3 framing), drop the main-side
  `max_segments_per_frame` cap entirely and let `process_pending_admissions`
  push every camera-window unfulfilled slot per frame; then the cap on
  the render-world drain becomes the sole rate gate. Either approach
  produces a queue that actually grows beyond `cap` when work is
  outstanding.

### F2 — high — the proposed composition_tests simulation is not faithful to production

- **Design file:line**: `12-architecture-v2.md` § Q5 + § Verification plan
  ("Concretely, the new test
  `main_frame_pushes_more_than_render_cap_overflow_carried`…") +
  composition_tests touch list item 5.
- **Code-grounded reason**:
  - The simulator at `composition_tests.rs:104-249`
    (`simulate_frame`) maintains a **sticky** `pending_admissions: Vec`
    that persists across calls (lines 129-137 retain on shift; lines
    219-223 the implicit "anything not picked stays" semantic). The
    second simulator main-frame call sees a partially-emptied pending
    set and admits the *next* tranche of segments.
  - Production at `residency.rs:744-754`
    (`process_pending_admissions`) recomputes candidates from scratch
    each call via `iter_bound().filter(!dispatched_once)`. With no
    intervening render dispatch (and therefore no `dispatched_once`
    update via `apply_dispatch_acks`), two consecutive main frames pick
    the **same** 4 slots.
  - The proposed test
    `main_frame_pushes_more_than_render_cap_overflow_carried`
    (`12-architecture-v2.md:488-506`) asserts that two
    `simulate_main_frame` calls produce 8 distinct queue entries. In
    production those calls produce 4 entries (one main frame's, then
    a redundant push of the same 4). The simulator passes; production
    fails. The simulation is not pinning the rate-divergence invariant
    it claims to.
  - Furthermore, the proposed simulator drains directly from
    `simulate_main_frame` into the queue (the design says
    "`simulate_main_frame(state, camera_seg, admit_quota)` that
    performs Passes 1-3 then DRAINS … into the simulator's own
    pending queue"). That conflates main-frame end with extract; in
    production the drain happens once per render frame, not once per
    main frame. The simulator must model the
    `simulate_extract_barrier` step independently to truly mirror the
    cadence mismatch.
- **Recommended amendment**: the simulator needs THREE primitives, not
  two: `simulate_main_frame` (passes 1-4, writes
  `residency.admissions_this_frame` and pushes ACKs to its own
  cross-world ACK mirror), `simulate_extract_barrier` (drains
  residency.admissions into the queue — fires once per render frame in
  the ratio test), `simulate_render_frame` (pops queue, dispatches).
  With this shape, the "main 2× render" test wires:
  `main; main; extract; render` repeatedly. The queue accumulates
  exactly what production accumulates, and any rate-gap regression
  surfaces.

### F3 — med — `HashMap::new()` is not a `const fn` in current stable Rust

- **Design file:line**: `12-architecture-v2.md` § Detailed touch list
  item 1 ("`HashMap::new()` is `const`-stable since Rust 1.83 — confirm
  at impl-time") + Assumption 6.
- **Code-grounded reason**:
  - Verified directly with the workspace toolchain (`stable`, currently
    rustc 1.95.0): `static M: Mutex<HashMap<u32, u32>> =
    Mutex::new(HashMap::new());` fails to compile with
    `error[E0015]: cannot call non-const associated function
    HashMap::<u32, u32>::new in statics`. The compiler explicitly
    suggests `std::sync::LazyLock`.
  - The architect's "stable since Rust 1.83" claim is wrong. `HashMap::new()`
    requires `RandomState::new()` for the default hasher, which is not
    const because it pulls process entropy. There is no stable Rust
    release in which `HashMap::new()` is const.
- **Recommended amendment**: the impl agent should plan on
  `std::sync::LazyLock<Mutex<HashMap<…>>>` (stable since 1.80) or
  `once_cell::sync::Lazy` from the start. Drop the const-fn fallback
  language in the design. Trivial mechanical change; calling out so the
  impl doesn't waste a build cycle.

### F4 — med — the soft revalidation in `pop_admissions_batch_indirection_validated` cannot enforce generation

- **Design file:line**: `12-architecture-v2.md` § Detailed touch list
  item 2 ("Behind the scenes,
  `pop_admissions_batch_indirection_validated` is the same helper as
  `pop_admissions_batch` but takes the indirection-table mirror…") +
  Q6 walk step 5.
- **Code-grounded reason**:
  - `StreamingExtractRender.window_indirection: Vec<u32>`
    (`noise_dispatch.rs:289-292`) maps `pack(local_xyz) → slot_id`. It
    does NOT carry per-slot generation. `WindowedSlotMap::generation_of(slot)`
    is main-world-only (`windowed_slot_map.rs:206-211`); the producer
    never sees it.
  - The design's claim "the producer reads the mirror inside
    `pop_admissions_batch_indirection_validated`; … the helper drops
    mismatched entries while holding the lock" cannot be literally
    true for generation matching. The most the helper can check is
    "slot is bound to SOMETHING" (indirection entry non-EMPTY). It
    cannot distinguish "bound to W_far at gen=1" from "bound to
    W_near at gen=2".
  - The Q6 race walk's step 5 acknowledges this implicitly: "Revalidates
    against the render-world indirection mirror (`window_indirection`
    on `StreamingExtractRender`, populated from main's window at
    extract time). The indirection mirror reflects the post-rebind
    state (W2 → S), so revalidation passes." That works for the *new*
    binding, but if a stale `(S, gen_old)` entry somehow survived the
    push-time consolidation, the soft revalidation would NOT catch it
    — it would happily pop and dispatch the stale entry against the
    new binding's slot region (writing W_far's noise into the slot the
    indirection now points at for W_near; visual corruption until the
    new binding's dispatch overwrites it).
  - Practically: the architect's defense is "the push-time
    consolidation catches it AND the apply_dispatch_acks generation
    guard catches the ACK". The push-time consolidation is the actual
    correctness layer; the soft revalidation is a stale-bound check,
    not a stale-generation check. The design's wording suggests
    otherwise.
- **Recommended amendment**: either (a) thread the live generations
  array through `StreamingExtractRender` so the soft revalidation
  becomes a TRUE generation check, or (b) re-word the design to be
  honest that the soft check only catches "slot now totally
  unbound", and document the push-time consolidation as the single
  load-bearing generation guard. (b) is fine if the push-time logic
  is exhaustive — which under the single-threaded main-world ordering
  argument in Q6 it is. But the design should not claim a guard the
  data doesn't support.

### F5 — low — queue worst-case bound (Q3) is over-stated but harmless

- **Design file:line**: `12-architecture-v2.md` § Q3 "Bounded queue size
  by construction" claims ≤ ~600 entries.
- **Code-grounded reason**: with the drain firing once per render frame
  (F1) AND main capped at 4 per frame, the queue size after one extract
  is ≤ 4 (deduped against itself). It cannot grow to 512 unless main
  pushes >cap per frame (i.e. unless F1's fix removes the main-side cap).
  Under F1's recommended fix (main pushes every frame instead of at
  extract), the 512 bound becomes plausible in shift-burst conditions.
- **Recommended amendment**: re-derive the queue bound after F1 is
  resolved. Memory footprint (~10 KiB) remains negligible either way.

### F6 — low — `dispatched_once` filter prevents queue-mediated re-pick across the rate gap

- **Design file:line**: `12-architecture-v2.md` § Q4 "What about main
  re-picking S 100 times before the render fires?" walk.
- **Code-grounded reason**: the Q4 walk concludes correctly — but only
  because main world overwrites `admissions_this_frame` each PreUpdate.
  That same overwrite is exactly what makes the F1 rate-cap fix not
  work. The two are coupled: the property that protects against
  duplicate dispatch (PreUpdate-clear) is the same property that
  prevents queue accumulation across main frames. Without changing one,
  you can't address the other.
- **Recommended amendment**: when F1 is resolved by pushing every main
  frame to the queue (not at extract), the rate fix and the
  no-duplicate-dispatch property both work because the queue's
  `(S, gen)` HashMap dedup handles same-`(S, gen)` idempotently
  (the architect's Q2 walk on this is correct in spirit). Mention this
  coupling explicitly in the design when F1 is fixed.

### F7 — low — Q7 gate-side change is correct; no infinite re-warmup loop

- **Design file:line**: `12-architecture-v2.md` § Q7 + gate-side touch
  list item 6.
- **Code-grounded reason**: verified at `farlands_walkback.rs:441-498`
  + `:707-716`. The `state.initialised` latch (lines 441-451) is
  only set at first entry to the driver; subsequent
  `AdvanceDistance → InitialWarmup` transitions don't re-run the
  initialisation block. `InitialWarmup` (lines 466-498) exits on
  either `settle_stable_ticks >= 4` or
  `sub_ticks >= FARLANDS_WARMUP_TICKS (= 1800)` and unconditionally
  transitions to `SettleAtSpawn`. The full state machine after one
  `AdvanceDistance` becomes
  `InitialWarmup → SettleAtSpawn → ShootSpawnInitial → … →
  AdvanceDistance` — terminates at `AllDone` when
  `distance_idx >= FARLANDS_DISTANCES.len()`. No infinite loop, no
  worse failure mode.
- **Recommended amendment**: none. Proceed with the one-token edit.

### F8 — low — "0 admissions visible to streaming_window.rs panic-diagnostic" is a non-issue (verified)

- **Design file:line**: `12-architecture-v2.md` § Detailed touch list
  item 7 — assumption that the panic-diagnostic at
  `streaming_window.rs:586` continues to work.
- **Code-grounded reason**: `pin_streaming_window_camera`
  (`streaming_window.rs:552`) runs in `Update`
  (`e2e/mod.rs:276`). `residency_driver` runs in `PreUpdate` and
  re-populates `admissions_this_frame` every main frame via
  `process_pending_admissions`. The render world's drain (whether
  done at extract or — under F1's fix — in a main-world post-driver
  system) does not affect the visibility of `admissions_this_frame`
  during `Update`. Verified consistent.

## Race walks reviewed

### Q4 race walk (main re-picks same slot N times before render fires) — PARTIAL PASS

- The walk correctly proves no duplicate dispatch occurs.
- The walk does NOT prove the rate fix works; in fact it inadvertently
  proves the rate fix doesn't work (step 4: "queue ends up with a single
  entry, not 100"). The architect treats this as a feature ("no
  queue blow-up"); the brief's success criterion #1 treats it as a
  bug. See F1 for the gap.

### Q6 race walk (gen=1 + gen=2 simultaneously) — PASS (modulo F4)

- Steps 1-4 are correct: the push-time consolidation in
  `push_pending_admissions` drops gen-1 entries when gen-2 arrives.
  Under single-threaded main-world ordering this is sound.
- Step 5's claim about indirection-mirror revalidation catching
  stale generations is wrong (see F4); the indirection mirror
  doesn't carry generations. But this doesn't break the race walk
  because step 4's push-time consolidation already removes the
  stale entry before step 5 can fail. The layered defense the
  architect describes is one effective layer (push-time) plus one
  ineffective layer (pop-time mirror) plus the existing
  `apply_dispatch_acks` generation guard (correct, present in HEAD
  at `residency.rs:828-836`).
- Verdict: the race closes, but for slightly different reasons
  than the architect claims. The design should be re-worded to
  acknowledge this (F4).

### Q3 queue-size walk — FAIL (over-states bound)

- Under the current design (drain at extract), the queue never
  reaches the ≤ 600 bound the architect claims; it's bounded at
  ≤ cap. Once F1 is fixed by main-side push-every-frame, the
  ≤ ~600 bound becomes the actual envelope, but it needs a clean
  re-derivation after F1 lands.

### Q7 gate re-entry race walk — PASS

- Verified at `farlands_walkback.rs:441-498`, `:707-716`. The
  proposed `AdvanceDistance → InitialWarmup` transition does NOT
  re-trigger the `state.initialised` block, has a deterministic
  predicate-driven exit, terminates at `AllDone`. No regression.

## Recommendation

**Re-architect — F1 is unresolvable in the current drain-at-extract
shape.** The design must move the queue push from the render-world
`extract_streaming_state` into a main-world per-frame system (e.g.
appended to `residency_driver`, or a new `PostUpdate` system). Once
that's resolved, F2 (simulation update) becomes a mechanical adjustment
(the simulator should model the per-main-frame push) and F3-F4 are
quick mechanical fixes. F5-F8 are documentation/walking-back tweaks.
The Q6 generation race + Q7 gate-side change are sound and survive
re-architecture.

Without F1 resolved, the SSIM gate post-impl will still produce 0/10 on
the rate-cap-dependent checks (rows 1-4 in the v1 walkback-identity
table), and the architect's "risk verdict: low — proceed to a single
impl agent" is unsupportable.

The orchestrator should NOT proceed to impl as-is. A short
re-architecture pass (Q1/Q3 redesign with the drain on the main side)
plus a re-review of the resulting simulation shape is the right next
step.
