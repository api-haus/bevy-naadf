# Farlands-precision Phase 12 — v2 architecture (cross-world admissions queue)

Pinned to HEAD `dfd19fd` (`checkpoint: v1 walkback fix landed but visibly
unchanged (pre-SSIM dispatch)`). Branch `feat/streaming-world`. Worktree
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`.

This file is the v2 design — read-only, no code edits. The v1 fix in HEAD
(generation tag plumbed through `(SlotIndex, u32)`) and the SSIM gate are
unchanged; this design slots a render-world-owned `pending_admissions`
queue between `extract_streaming_state` and the producer node so admissions
queued by main-world frames that don't get extracted are not lost.

## Design (2026-05-19)

### Load-bearing data-flow change

Today the admissions data flow is:

```
main PreUpdate                  render ExtractSchedule              render PostProcess
─────────────                   ──────────────────────              ──────────────────
residency_driver:                                                  
  admissions.clear()        →                                      
  process_pending_admissions  
  fills admissions =                                               
    Vec<(W, S, gen)>                                               
                            →   extract_streaming_state:           
                                  StreamingExtractRender           
                                  .admissions_this_frame =         
                                  residency.admissions.clone()    →   producer (mod.rs:3208):
                                                                       for (W, S, gen) in admissions:
                                                                         dispatch noise+chunk_calc+bounds
                                                                         push (S, gen) ACK
```

Failure mode (`11-ssim-and-v1-diagnosis.md` § D1 (γ)): main world runs ~2×
render world. Between two render extracts, two main PreUpdate ticks each
fire `admissions.clear()` at `residency.rs:529` and repopulate via
`process_pending_admissions` at `residency.rs:744-764`. The extract observes
the *latest* main frame's snapshot only; the prior main frame's admissions
slot-IDs are either lost or get spuriously re-picked (they aren't in
`dispatched_once` yet — the ACK only lands on a frame whose render world
actually extracted+dispatched). The observed steady-state dispatch rate
2/frame instead of the configured 4/frame at
`cli.rs:124-125` is the symptom.

Post-fix data flow:

```
main PreUpdate                  render ExtractSchedule              render PostProcess
─────────────                   ──────────────────────              ──────────────────
residency_driver:                                                  
  admissions.clear()                                               
  process_pending_admissions  
  fills admissions =                                               
    Vec<(W, S, gen)>                                               
                            →   extract_streaming_state:           
                                  DRAIN residency.admissions       
                                  (std::mem::take)                 
                                  INTO PENDING_ADMISSIONS          
                                  Mutex<HashMap<                   
                                    (SlotIndex, u32),              
                                    WorldSegmentPos>>              
                                                                  →   producer (mod.rs:3208):
                                                                       POP up to max_segments_per_frame
                                                                       entries from PENDING_ADMISSIONS
                                                                       (sorted by gen-ascending →
                                                                        keep highest gen per slot)
                                                                       for each (W, S, gen):
                                                                         revalidate (S → still bound
                                                                           AND generation_of(S)==gen
                                                                           visible via the
                                                                           StreamingExtractRender mirror)
                                                                         dispatch noise+chunk_calc+bounds
                                                                         push (S, gen) ACK
```

`PENDING_ADMISSIONS` is a sibling of `PENDING_DISPATCHED_ONCE_SLOTS`
(`noise_dispatch.rs:442-443`) — a static `Mutex<…>` cross-world accumulator.
Direction is reversed: main APPENDS via the extract drain; render POPS via
the producer. This shape exactly mirrors `PENDING_CLEAR_ON_BIND_SLOTS`
(`noise_dispatch.rs:392-393`), which is the canonical "extract DRAINS main
into a static accumulator, render world consumes" pattern.

### Detailed touch list (file:line + signature change)

1. **`crates/bevy_naadf/src/streaming/noise_dispatch.rs`** —
   - Add `pub static PENDING_ADMISSIONS:
     std::sync::Mutex<HashMap<(SlotIndex, u32), WorldSegmentPos>> =
     std::sync::Mutex::new(HashMap::new());` adjacent to the existing
     `PENDING_DISPATCHED_ONCE_SLOTS` at line 442. `HashMap::new()` is
     `const`-stable since Rust 1.83 — confirm at impl-time; if the const
     constructor is not stable in the workspace's toolchain, fall back to
     `once_cell::sync::Lazy` (already a transitive dep via bevy) and treat
     as a near-zero-cost lazy-init.
   - Add helper `pub fn push_pending_admissions(drained:
     Vec<(WorldSegmentPos, SlotIndex, u32)>)` — accepts a fully-drained
     batch from main and merges into the queue. Per-entry behaviour at Q6:
     for each `(W_new, S, gen_new)`, look up the existing entry by key
     `(S, *)`; if any existing entries on this slot, drop the ones with
     `gen < gen_new` (they're stale by construction) — keep the highest
     gen seen so far. After cleanup, insert `(S, gen_new) → W_new`.
   - Add helper `pub fn pop_admissions_batch(cap: usize, window:
     &WindowedSlotMap) -> Vec<(WorldSegmentPos, SlotIndex, u32)>` — pops
     up to `cap` entries (the render-world cap). Inside the lock: collect
     the keys to a `Vec<(SlotIndex, u32)>` sorted by gen-descending then
     by `(SlotIndex, ascending)` for determinism; for each candidate,
     revalidate via the supplied `window` reference (cheap O(1)) — only
     pop if `window.lookup_world(slot).is_some() &&
     window.generation_of(slot) == gen`; discard mismatched entries while
     holding the lock. Return up to `cap` validated pairs. The
     window-revalidation step inside the lock keeps the contract tight
     even if a future caller forgets to call it.
   - Add `pub fn pending_admissions_count() -> usize` — observability for
     the diagnostics surface (`StreamingDiagnostics`) and a future log
     line. Mirrors `pending_dispatch_ack_count` (line 494).
   - Modify `extract_streaming_state` at the streaming branch
     (`noise_dispatch.rs:618-641`): replace
     `admissions_this_frame: residency.admissions_this_frame.clone()` (line
     621) with `admissions_this_frame: Vec::new()` AND prepend a drain into
     the cross-world queue:
     ```rust
     // farlands-precision Phase 12 — drain main's per-frame admissions
     // into the cross-world queue so a render frame that doesn't run
     // between two main frames doesn't lose admissions.
     let drained: Vec<(WorldSegmentPos, SlotIndex, u32)> =
         std::mem::take(&mut residency.admissions_this_frame);
     if !drained.is_empty() {
         super::noise_dispatch::push_pending_admissions(drained);
     }
     ```
     placed BEFORE the `commands.insert_resource(StreamingExtractRender{…})`
     so the take fires while the `Residency` mutable borrow is live.
     `StreamingExtractRender.admissions_this_frame` retains its existing
     type (`Vec<(WorldSegmentPos, SlotIndex, u32)>`) and is populated
     empty — the producer pulls from the static queue instead. The field
     stays for two reasons: backward-compat for the e2e diagnostic
     histogram at `streaming_window.rs:586` which iterates this Vec, and
     so the v1 generation-tag wiring remains observable at the same
     fields.
2. **`crates/bevy_naadf/src/render/construction/mod.rs`** —
   - At the producer's streaming branch (`mod.rs:3177-3208`): replace
     `let admissions = &streaming_extract.admissions_this_frame;`
     (line 3177) with a `pop_admissions_batch` call:
     ```rust
     // farlands-precision Phase 12 — pull up to N admissions from the
     // cross-world queue. The queue dedups by (SlotIndex, generation)
     // and revalidates against the live indirection state so we never
     // dispatch for a slot/gen pair that has been evicted-and-re-bound
     // since the admission was queued.
     //
     // NOTE: the producer does NOT have direct access to the main-world
     // `WindowedSlotMap`. Revalidation uses the indirection table mirror
     // on StreamingExtractRender as a proxy: a slot whose generation
     // we hold AND whose indirection entry is non-EMPTY is "currently
     // bound to SOMETHING"; full generation revalidation happens at the
     // ACK gate (apply_dispatch_acks at residency.rs:801-839), where
     // it has the live window.
     let cap_n = (residency_max_segments_per_frame_from_extract) as usize;
     let admissions: Vec<(WorldSegmentPos, SlotIndex, u32)> =
         crate::streaming::pop_admissions_batch_indirection_validated(
             cap_n,
             &streaming_extract.window_indirection,
             &streaming_extract.window_origin,
             streaming_extract.window_size_uvec3,  // see below
         );
     ```
   - Behind the scenes, `pop_admissions_batch_indirection_validated` is
     the same helper as `pop_admissions_batch` but takes the
     indirection-table mirror rather than the `WindowedSlotMap`. This is
     a SOFT revalidation in the render world; the HARD revalidation at
     `apply_dispatch_acks` (already in HEAD) catches anything the soft
     pass misses. See Q6 for why both layers are needed and how the
     interaction is consistent under the `gen-descending` ordering.
   - The cap `residency_max_segments_per_frame_from_extract`: the
     producer does not currently know the cap. Two viable shapes:
     (a) thread `max_segments_per_frame: u32` through
     `StreamingExtractRender` as a new field, populated from
     `residency.max_segments_per_frame` (`residency.rs:90`); the extract
     at `noise_dispatch.rs:618` already has access. (b) hard-code 4 on
     the producer side. **Pick (a)**: the residency's runtime configurable
     cap (CLI `--max-segments-per-frame` at `cli.rs:124-125`) must remain
     load-bearing; hard-coding 4 in the producer creates a hidden
     `cli.rs:125 vs producer-magic-4` divergence that contradicts the
     `feedback-ssot-vs-agentic-divergence` invariant for streaming
     constants. Add field `max_segments_per_frame: u32` on
     `StreamingExtractRender` (`noise_dispatch.rs:254-347`) and populate
     from `residency.max_segments_per_frame` at line 618.
   - Loop iteration at line 3208 becomes
     `for (world_seg, slot, slot_gen) in admissions.iter()` (unchanged in
     destructure shape — `admissions` is now an owned `Vec<…>` rather
     than `&Vec<…>` reference; `.iter()` works either way).
3. **`crates/bevy_naadf/src/streaming/residency.rs`** —
   - `process_pending_admissions` (lines 731-787): the per-frame cap at
     line 732 (`let cap = residency.max_segments_per_frame as usize;`)
     is preserved AS-IS in main world. Rationale at Q3 — main-side
     cap stays as a soft signal; the load-bearing cap is in the
     render-world drain. The function's other invariants
     (filter by `!dispatched_once`, sort by `dsq`) are unchanged.
   - `Residency::admissions_this_frame` (line 83): still owned by
     main world, still populated per-frame; the difference is that
     extract DRAINS via `std::mem::take` instead of cloning. The next
     `residency_driver` PreUpdate's `admissions_this_frame.clear()` at
     line 529 becomes a no-op on a Vec that's already empty (cheap; no
     correctness change).
4. **`crates/bevy_naadf/src/streaming/mod.rs`** —
   - Re-export the new public symbols in the `pub use noise_dispatch::{…}`
     block (lines 52-61): `pending_admissions_count`,
     `push_pending_admissions`, `pop_admissions_batch_indirection_validated`.
5. **`crates/bevy_naadf/src/streaming/composition_tests.rs`** —
   - Add a `simulate_render_frame(state, cap)` helper that mirrors the
     render-world side: pop up to `cap` entries from the simulator's
     `pending_admissions` queue, push ACKs to `pending_ack_slots`.
   - Refactor `simulate_frame` into `simulate_main_frame(state,
     camera_seg, admit_quota)` that performs Passes 1-3 then DRAINS
     `pending_admissions` (the new render-side queue's main-side mirror)
     into the simulator's own pending queue. The existing six tests
     (T1-T6 + the v1 race regression test) get adjusted to call
     `simulate_main_frame` + `simulate_render_frame` per "step". For
     backward-compat the existing semantics (main:render = 1:1) are
     preserved by calling both helpers once per `simulate_frame`-style
     iteration; per-test overrides allow the new "main 2x render"
     trace.
   - Add new test `main_frame_pushes_more_than_render_cap_overflow_carried`:
     1. Two main frames in a row push 4 admissions each = 8 total. No
        render frame between them. The simulator's queue must contain
        all 8 entries (or 8 deduped, if any slot duplicates).
     2. Render frame pops 4 (the cap). Queue retains 4.
     3. Next render frame pops 4. Queue empty.
     4. Final assertion: all 8 admissions land in `dispatched_once`
        after the natural ACK drain.
   - Add new test `stale_admission_for_evicted_slot_dropped_by_revalidation`:
     mirrors the v1 race but for the admission queue rather than the
     ACK queue. Bind W_far→S(gen=1); push (W_far, S, 1) to admissions
     queue. Evict via origin shift. Rebind W_near→S(gen=2); push
     (W_near, S, 2). Render frame pops: the new helper drops (S,1)
     because gen-descending puts (S,2) first; revalidation against the
     window (which now has gen=2) accepts (S,2), discards (S,1).
6. **`crates/bevy_naadf/src/e2e/farlands_walkback.rs`** — gate-side change
   (Q7 detail; see § Gate-side change below):
   - Modify the `AdvanceDistance` arm at lines 707-716: change the
     `else` branch's next sub-phase from `FarlandsSubPhase::SettleAtSpawn`
     (line 712) to `FarlandsSubPhase::InitialWarmup`. With v2's correct
     per-frame dispatch rate, `InitialWarmup`'s predicate-driven exit
     fires cleanly per distance. The wider settle budget
     (`FARLANDS_WARMUP_TICKS = 1800` at line 110) gives every distance
     a generous cold-start re-converge window.
7. **`crates/bevy_naadf/src/e2e/streaming_window.rs`** — line 586's
   iteration over `residency.admissions_this_frame` continues to work
   because main-world still populates that Vec each PreUpdate (the
   extract drains AFTER the main frame's Update runs, so for any single
   main frame the Vec is non-empty during the Update window when the
   panic-diagnostic might fire). No change needed.

## Decisions & rejected alternatives

### Q1 — Where does the `pending_admissions` queue live?

**Chosen: a static `Mutex<HashMap<(SlotIndex, u32), WorldSegmentPos>>` in
`noise_dispatch.rs`, sibling to `PENDING_DISPATCHED_ONCE_SLOTS` (line 442)
and `PENDING_CLEAR_ON_BIND_SLOTS` (line 392).**

Rationale:

- **Symmetry with the canonical Phase 2.13 ACK accumulator pattern.** Both
  PENDING_DISPATCHED_ONCE_SLOTS (line 442) and PENDING_CLEAR_ON_BIND_SLOTS
  (line 392) are static Mutexes. Their docstrings ("Why static: same
  rationale as PENDING_CLEAR_ON_BIND_SLOTS — the render-world
  `naadf_gpu_producer_node` writes from inside the render graph's
  `Core3d::PostProcess` set; passing a `Resource` borrow into the node
  would require it on the node's `In<…>` query…", `noise_dispatch.rs:405-410`)
  explain *exactly* why a render-graph node can't depend on a Bevy
  `Resource` borrow. The same constraint binds the producer node's
  admissions read site. **Reuse the canonical pattern, do not invent a
  new ECS-resource flow.**
- **Cross-world cadence independence.** The queue must survive between
  extracts AND between producer-node runs. A render-world `Resource` is
  scheduled in `ExtractSchedule` (writable by extract) and in
  `Core3d::PostProcess` (readable by producer), but the producer node
  uses `Res<…>` queries — it can't drain a `ResMut<…>` from inside the
  render graph. A static Mutex bypasses this entirely.

**Rejected alternatives:**

- **A render-world `Resource` initialised in `StreamingPlugin::build`.**
  Rejected — the producer node lives in `Core3d::PostProcess` and reads
  resources via `Res<…>` queries; mutating a queue from inside the
  render-graph node requires either `ResMut` (which the render graph
  doesn't grant) or a `Mutex` field on the resource — at which point
  the resource wrapper adds nothing over a static Mutex.
- **Embedding into `StreamingExtractRender` as a `HashMap` field.**
  Rejected (and the brief flags this as anti-pattern): the resource is
  rebuilt every extract via `commands.insert_resource(…)` at lines 535
  and 618, which would discard whatever the queue accumulated. Defeats
  the entire purpose of "queue survives across render frames".
- **A render-world `Resource` plus a `clear-on-read` semantic.** Rejected
  — adds machinery without solving the fundamental ECS-vs-render-graph
  borrow mismatch.

### Q2 — Key + value shape of the dedup HashMap

**Chosen key: `(SlotIndex, u32 = generation)`. Chosen value: `WorldSegmentPos`.**

Why this exact pair (and not just `SlotIndex` or just `WorldSegmentPos`):

- The producer's per-admission dispatch needs the world segment to
  compute `seg_origin_v` (`mod.rs:3210-3211`) and the slot+gen to push
  the ACK (`mod.rs:3435`). All three pieces are required by the
  existing producer loop; separating them across maps is needless
  ceremony.
- Keying on `(SlotIndex, u32)` rather than `SlotIndex` alone allows
  the queue to hold both `(S, gen=1)` and `(S, gen=2)` simultaneously
  if both arrive between two render extracts (e.g. eviction + rebind
  happened in the gap). This is the canonical
  case the v1 generation tag was designed for, mirrored upstream to
  admissions.

**Handling re-pick of SAME slot at SAME generation (main re-queues
between extracts):**

Walked: main frame 1 picks `(W, S, gen=1)`. Pushes onto admissions Vec.
Extract has not yet run. Main frame 2 starts: `admissions.clear()` at
line 529. `apply_dispatch_acks` (line 801) drains PENDING — but the
producer hasn't fired, so PENDING is empty. `process_pending_admissions`
re-collects candidates: S is still bound to W AND still not in
`dispatched_once` → S is picked again. Main frame 2 admissions =
`(W, S, gen=1)` (same gen, because the slot hasn't been rebound).
Extract drains main frame 2's admissions into the queue. Queue insertion
sees `(S, 1) → W`; the existing entry is `(S, 1) → W` (same). HashMap
upsert is idempotent on identical keys+values: dedupe **for free**.

**Handling re-pick of SAME slot at NEW generation (eviction+rebind
between picks):**

Walked: main frame 1: bind W_far→S, gen=1; push `(W_far, S, 1)`.
Extract has not yet run. Main frame 2 PreUpdate: camera teleport
detected (or ordinary segment crossing). residency_driver shifts
origin. on-evict callback for S removes from `dispatched_once`.
Rebind W_near→S, gen=2. Push `(W_near, S, 2)`. Extract runs. The
queue now sees both `(S,1) → W_far` AND `(S,2) → W_near` — two
entries on the same SlotIndex with different generations. The
helper at insertion (`push_pending_admissions`) detects this case
and DROPS the entries with `gen < gen_new` (gen=1 entry), keeping
only `(S, 2) → W_near`. The producer never dispatches the stale
W_far. Saves one wasted noise+chunk_calc+bounds dispatch (~10 ms
of GPU time). Necessary correctness rather than ergonomics — see
Q6 race walk.

**Rejected alternative — HashMap keyed by SlotIndex alone with
generation in the value:**

Would force a "should I overwrite?" decision at insertion time. With
`(S, gen)` as the key the dedup happens via map semantics (insertion
naturally upserts on key collision). The "drop older gens" semantic
is a single linear scan in `push_pending_admissions`.

**Rejected alternative — separate `Vec<(SlotIndex, u32)>` keys +
`HashMap<SlotIndex, WorldSegmentPos>` values:**

Two structures to keep in sync; tighter to inline.

### Q3 — Where does the dispatch cap go?

**Chosen: cap in the RENDER world (in the drain helper). Main world
keeps its existing per-frame cap as a soft signal.**

Specifically: `pop_admissions_batch_indirection_validated(cap, …)` in
`noise_dispatch.rs` is the load-bearing rate gate. Main's
`process_pending_admissions` still respects `max_segments_per_frame`
(line 732); that cap is now an upper bound on how much main world
pushes per frame, not the rate gate for actual GPU dispatch.

Justification:

- **Render-world owns the dispatch.** Whatever cap the producer
  enforces IS the actual rate the streaming pipeline runs at. Main
  world has no visibility into the render-app frame cadence; capping
  main-side leaks the same cadence-mismatch bug back in via a different
  knob.
- **Bounded queue size by construction.** The residency window is fixed
  at 512 slots (16×2×16 per `WORLD_SIZE_IN_SEGMENTS` referenced at
  `residency.rs:156`). At any moment the queue can hold at most one
  entry per (SlotIndex, gen) pair — and since the slot's `dispatched_once`
  filter at `residency.rs:747` excludes already-dispatched slots,
  main can't keep re-pushing the same `(S, gen)`. The worst-case queue
  size is therefore **512 entries × small-N for generation churn** —
  in practice ≤ ~600 even under aggressive teleport-driven rebinds
  (the gate's teleport-back is the worst-case workload; one slot can
  carry at most 2 in-flight generations because the third gen requires
  the second gen's ACK to land which requires its render dispatch
  which has either happened (queue empty for that slot) or is in
  the current pop). Memory footprint: 512 × `(u32 + u32 + 3·i32) ≈
  20 bytes` = ~10 KiB — negligible.
- **Belt-and-suspenders considered.** Capping BOTH sides was
  considered. Rejected as redundant complexity: under the dedup
  semantics in Q2, main can fire-hose without unbounded growth.

**Rejected: main-side cap stays load-bearing.** This is the current
shape; the symptom proves it's the wrong place for the cap because
main runs at a different cadence than render.

**Rejected: remove main-side cap entirely.** The cap also serves a
secondary purpose — it bounds the main-side `iter_bound().filter()`
sort cost per frame. At full-512 every frame the sort is still cheap
(O(512 log 512) ≈ 4600 comparisons; trivial), but the explicit cap
documents intent and is a soft regression sentinel ("if main pushes
more than expected per frame, the residency layer has a higher-level
bug").

### Q4 — Main-world `dispatched_once` flow while the queue is in flight

Walk: render world pops `(W, S, gen)`, dispatches, pushes `(S, gen)` to
PENDING_DISPATCHED_ONCE_SLOTS. Main world's NEXT PreUpdate (could be
many main frames later under v2 — but the next render frame won't pop
the same `(S, gen)` again because:

1. Inside the lock during pop, the helper revalidates against the
   render-world's indirection table mirror (the soft validation) AND
2. Even without that, popping REMOVES the entry from the HashMap.

So same-`(S, gen)` cannot fire twice from the queue.

What about main re-picking S 100 times before the render fires?

Walked:

1. Main frame N PreUpdate: residency_driver runs; admissions.clear();
   process_pending_admissions picks (W, S, gen=1) (S not yet in
   dispatched_once). admissions = [(W, S, 1)]. Update fires.
2. Main frame N+1 PreUpdate: residency_driver runs; admissions.clear();
   apply_dispatch_acks drains PENDING (empty — render hasn't fired
   yet). process_pending_admissions picks again — S is still not in
   `dispatched_once`, still bound to W. admissions = [(W, S, 1)] again
   (same gen, same world; slot wasn't rebound).
3. … 98 more main frames repeat step 2.
4. Render frame extract runs. The extract DRAINS main's `admissions_this_frame`
   each time (via `std::mem::take`). But — wait — extract runs ONCE per
   render frame, not once per main frame. The extract observes only
   the LATEST main frame's admissions (Vec). So extract drains main
   frame N+99's admissions = [(W, S, 1)]. push_pending_admissions
   merges into queue: queue now has {(S, 1) → W}. The earlier 99
   identical pushes from main frames N through N+98 never reach the
   queue because main world overwrote its own Vec each PreUpdate. The
   queue ends up with **a single entry**, not 100. ACK is pushed once
   when producer fires; main frame N+100's apply_dispatch_acks marks
   S dispatched. From N+101 onward, S is filtered out of
   `process_pending_admissions` candidates. No wasted work; no
   queue blow-up.

This is in fact the SAME behaviour the v1 main-side already exhibits.
The v2 fix doesn't change `dispatched_once` semantics; it just opens
the time window between dispatch and ACK without inducing duplicate
dispatches because the queue dedupes identical `(S, gen)` keys.

If main and render were perfectly 1:1 the v2 fix would be functionally
identical to v1 (because each main frame's admissions get drained
intact). The fix matters only when the cadences diverge — main world
running slower than render world (the dispatched_once-protected case)
is also handled; only the rate-divergence-with-loss case (main 2×
render) is functionally different.

### Q5 — Composition-tests simulation update

**Chosen: refactor `simulate_frame` into `simulate_main_frame` +
`simulate_render_frame`; backward-compat via a wrapper that calls both
once per legacy step.**

Justification:

- **The simulator's value is being faithful to production.** Production
  has TWO worlds with potentially-different cadences; a 1:1 simulator
  hides exactly the race the v2 fix targets. The user's feedback
  memory `feedback-primitives-then-analytical-invariants` explicitly
  calls for "test primitives independently first, then composition,
  then e2e; system must self-report unfulfilled state analytically".
  The composition-test layer is the right place to pin the new
  cadence-divergence invariant.
- **The legacy six tests stay green.** Wrap `simulate_main_frame +
  simulate_render_frame` into a `simulate_frame_one_to_one` that
  preserves the current 1:1 semantics. Existing tests call that
  wrapper; new race tests call the helpers directly.

**Rejected alternative — add a "render-per-main-step" ratio parameter.**
Rejected as less clear: the test reader can't tell at a glance
whether "ratio=2" means "main fires twice between renders" or "render
fires twice between mains". Explicit helpers are unambiguous.

**Concretely, the new test `main_frame_pushes_more_than_render_cap_overflow_carried`
proves the cap relocation:**

```
state = SimState::new(4);
simulate_main_frame(&mut state, IVec3::ZERO, 4);   // 4 admissions queued
simulate_main_frame(&mut state, IVec3::ZERO, 4);   // 4 more queued (different slots)
                                                    // queue has 8 entries
simulate_render_frame(&mut state, 4);              // pops 4 (cap)
                                                    // queue retains 4
assert_eq!(state.pending_admissions_queue_len(), 4);
simulate_render_frame(&mut state, 4);              // pops the rest
assert_eq!(state.pending_admissions_queue_len(), 0);
// ACKs drain over the next main frames
for _ in 0..2 {
    simulate_main_frame(&mut state, IVec3::ZERO, 4);
}
assert_eq!(state.diagnostics().dispatched_once_slots, 8);
```

The exact assertions and helper signatures are an impl-time choice;
the test SHAPE is the contract.

### Q6 — Generation tag interaction (race walk)

**Chosen: the queue's `(SlotIndex, gen)` key + the in-lock `push_…`
helper's "drop older gens for the same slot" logic + the in-lock
`pop_…` helper's revalidation against the indirection table.**

The race walk (from the brief, completed):

1. Frame N main: bind S→W1, gen=1. admissions = [(W1, S, 1)].
2. Frame N main end: extract drains. Queue insertion via
   `push_pending_admissions([(W1, S, 1)])`. Queue state:
   `{(S, 1) → W1}`.
3. Frame N+1 main PreUpdate (BEFORE the render frame N+1 fires):
   residency_driver shifts (camera moved). S evicted; on-evict
   strips from `dispatched_once`. S rebinds to W2, gen=2.
   admissions = [(W2, S, 2)].
4. Frame N+1 main end: extract drains. `push_pending_admissions(
   [(W2, S, 2)])`. Inside the helper:
   - Existing entries on slot S: `{(S, 1) → W1}`.
   - New entry has gen=2 > 1. **Drop the (S, 1) entry.**
   - Insert `(S, 2) → W2`.
   - Queue state: `{(S, 2) → W2}` ONLY. The stale W1 entry is
     gone before the producer ever sees it.
5. Frame N+1 render: producer calls
   `pop_admissions_batch_indirection_validated(4, …)`. Sorts queue
   keys by gen-descending → only candidate is `(S, 2)`. Revalidates
   against the render-world indirection mirror (`window_indirection`
   on `StreamingExtractRender`, populated from main's window at
   extract time). The indirection mirror reflects the post-rebind
   state (W2 → S), so revalidation passes. Pop `(W2, S, 2)`.
   Dispatch. ACK `(S, 2)`.
6. Frame N+2 main PreUpdate: apply_dispatch_acks drains
   `(S, 2)`. `lookup_world(S) == Some(W2)` AND `generation_of(S)
   == 2`. Both guards pass. Insert S into `dispatched_once`.
   process_pending_admissions filters S out as already dispatched.

**Net result: only ONE dispatch fires (the correct one, gen=2).** The
race the brief described (HashMap iteration order non-determinism
firing the WRONG dispatch last) is precluded because the queue
**never holds both `(S, 1)` and `(S, 2)` simultaneously** — the
push helper consolidates on insertion.

What if the extract observation order is reversed — gen=2 inserted
BEFORE gen=1? That can't happen: insertion order in the queue
mirrors main-world frame order, and main-world frame N's gen-1 push
happens-before main-world frame N+1's gen-2 push (single-threaded
main world, deterministic ordering). The extract at line 618 fires
in `ExtractSchedule` which is sequential within a render-app frame;
the helper's lock provides total ordering for cross-frame inserts.

**The indirection-mirror revalidation in `pop_…` is the second
safety net.** If somehow a stale `(S, gen_old)` slips through (e.g.
a future refactor breaks the push helper's drop-older-gen logic),
the pop-time revalidation catches it: `window_indirection[pack(local_of_W1)]`
no longer maps to S (the rebind to W2 changed the indirection),
so the soft-revalidation drops it. Layered defense.

**The hard revalidation at `apply_dispatch_acks`** (residency.rs:828-836,
unchanged from v1) catches the final case: a `(S, gen=1)` ACK that
somehow fired (against pre-v2 expectations) is dropped because
`generation_of(S) == 2 != 1`. The v1 invariant remains intact.

**Rejected alternatives for Q6:**

- **HashMap iteration order is "fine, just pick one":** Demonstrated
  unsafe under the user-walked race. Order-of-pop determines final
  slot contents. Rejected.
- **Pop-time gen-ascending order, dispatching ALL entries for a
  slot in sequence:** Would dispatch the stale gen=1 then overwrite
  with gen=2. Two dispatches; the second one wins. Correct outcome
  but wastes 10 ms of GPU work per stale entry. Rejected — the
  push-time consolidation costs O(small-N) HashMap iteration; far
  cheaper than the wasted dispatch.
- **Revalidate at pop time only (no push-time consolidation):**
  Vulnerable to the brief's iteration-order race if the pop helper
  iterates the HashMap directly. The push-time consolidation
  removes the race at insertion. Rejected as strictly weaker.

### Q7 — Gate-side change

**Chosen: change `AdvanceDistance → SettleAtSpawn` to
`AdvanceDistance → InitialWarmup` at
`farlands_walkback.rs:707-716`. This is INDEPENDENT of the rate-cap
fix, not obviated by it.**

Justification:

- `SettleAtSpawn` and `InitialWarmup` use the SAME predicate
  (`settle_predicate_holds`, defined at lines 454-459). They
  differ only in budget:
  `FARLANDS_WARMUP_TICKS = 1800` for `InitialWarmup` (line 110)
  and `FARLANDS_SETTLE_MAX_TICKS = 1800` for `SettleAtSpawn`
  (line 119). Both at 1800 = 30 s at 60 fps.
- **Why InitialWarmup re-entry matters semantically (gate-design
  flaw uncovered by v3 diagnosis at `09-diagnosis-v3-walkback.md`
  § Q3):** at the per-distance entry, the residency state
  inherits the prior distance's spawn-after-walkback partial-
  settle. Even after the v2 rate-cap fix raises the per-frame
  dispatch rate to 4, the previous distance's `SettleAtSpawnBack`
  might have finished with the predicate holding for 4 frames
  but with TAA history or W3-chain bounds still mid-converging
  for noise patterns at the prior far-distance's seg_origin.
  Re-entering `InitialWarmup` per distance is the analytical
  cold-start re-entry: it forces the predicate to hold for 4
  CONSECUTIVE frames again with the new spawn-pose's settled
  state, isolating the per-distance `01-spawn-initial` capture
  from any prior-distance hysteresis.
- **Quantitative analytical floor after a teleport-back.** Under
  v2's correct 4-per-frame rate:
  - 512 slots / 4 per frame = 128 frames to drain a full
    eviction+rebind under camera teleport (worst case).
  - Plus 4 frames for the settle predicate to hold stably.
  - Plus ~1 frame for ACK round-trip (queue insertion + extract
    + producer + ACK push + apply_acks).
  - Floor: 128 + 4 + 1 ≈ 133 frames.
  - `FARLANDS_SETTLE_MAX_TICKS = 1800` covers this 13× over. The
    budget is the fail-safe; the predicate-driven exit fires at
    ~135 frames. Plenty of slack.

The rate-cap fix in §1-§5 alone IS NOT sufficient to make the
gate pass — the gate-design flaw is independent. Without the
gate change, each non-first-distance `01-spawn-initial` inherits
the prior distance's `03-spawn-after-walkback` state. Under v2
the inheritance is "fully-settled-correct" (the v2 fix means
`SettleAtSpawnBack` actually settles) but the captures are
still chronologically dependent on the prior teleport sequence,
so cold-start determinism (SSIM cross-distance) is not pinned
unless each `01-spawn-initial` runs from a fresh cold-start.

Both changes (rate-cap + gate re-entry) are required for
SSIM ≥ 0.9 across all 10 checks.

**Rejected alternative — only change the rate-cap fix, leave
`AdvanceDistance → SettleAtSpawn`:**

Rejected: cold-start determinism is gated on the per-distance
state being equivalent. Without re-entering InitialWarmup, the
inheritance chain through teleports is preserved across the
distance sweep, so the 6 cross-distance SSIM checks (5-10 in
the v1 results table) will continue to FAIL even with the
rate-cap fix.

**Rejected alternative — only change the gate, leave the rate-cap
bug:**

Rejected: walkback-identity SSIM checks 1-4 are STILL FAIL because
the per-distance settle can't actually reach `unfulfilled == 0`
within budget under the half-rate dispatch.

### Other rejected alternatives

- **Reverse the data flow** — main world drains a render-pushed
  queue, render world produces admissions. Rejected — the residency
  decisions (which segments to admit, what generation, what camera
  proximity) require main-world state (`Residency`, the camera
  pose). The render world has no access to that. Production-side
  data flow stays.
- **Buffer admissions on the main side via a `VecDeque`** — would
  let the main side bound itself but doesn't address the extract
  cadence. Same cadence-mismatch bug, just moved earlier in the
  pipeline.
- **Pipelined-render flag on `App::insert_resource`** — Bevy supports
  single-threaded render apps via `MainThreadOnly`. Rejected as
  excessive — disabling pipelined rendering for a streaming-only
  preset compromises framerate across the entire app.
- **Replace `HashMap` with `Vec<Option<…>>` indexed by SlotIndex** —
  considered for the queue. Rejected: `Vec<Option<(WorldSegmentPos,
  u32)>>` is `512 × ~24 bytes = 12 KiB`, comparable to HashMap memory,
  but doesn't naturally express "the queue can hold zero entries"
  efficiently. HashMap iteration is the cleaner sort-then-pop primitive.

## Assumptions made

1. **Main-vs-render-world cadence ratio is 2:1 (or thereabouts).**
   The SSIM diagnostic's 0.23 slots/frame measurement against a
   configured 4 slots/frame implies the producer fires every other
   render frame OR the render world fires at half main rate.
   `11-ssim-and-v1-diagnosis.md` § D1(γ) walks the timestamp
   evidence: main world ~117 fps, render world ~60 fps with vsync,
   giving the half-cadence interpretation. In production (non-vsync)
   ratios may differ; the v2 fix is correct under ANY ratio because
   the queue is cadence-agnostic. The 2:1 is just the easiest case
   to reproduce in the gate.
2. **Residency window's 512-slot bound is hard.** Set at
   `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)` (the constant referenced
   at `residency.rs:43-46` and at `residency.rs:137-141`). Streaming
   preset is the only consumer; non-streaming presets don't have a
   `Residency` and bypass this code path. If a future preset bumps
   the window past 512 the queue memory grows linearly — still
   negligible at ≤ 100 KiB / 16 KiB-slot.
3. **`max_segments_per_frame = 4` is the default (`cli.rs:124-125`).**
   Threaded through `StreamingExtractRender` as a new field so the
   producer reads the same value the residency uses, avoiding a
   silent SSoT divergence (the `feedback-ssot-vs-agentic-divergence`
   memory). User can override via `--max-segments-per-frame`; the
   queue's pop helper respects whatever the residency reports.
4. **`HashMap`'s iteration non-determinism is real but handled by the
   sort step.** The pop helper SORTS keys before popping, so
   iteration order doesn't leak into observable behaviour. The
   ordering chosen (gen-descending then SlotIndex-ascending)
   resolves both the "latest gen wins" requirement and gives
   deterministic dispatch ordering for the composition tests.
5. **The `composition_tests` simulation's existing six tests pin the
   1:1 cadence semantics.** Backward-compat shim `simulate_frame_one_to_one`
   preserves them. New tests for the 2:1 cadence use the
   `simulate_main_frame` + `simulate_render_frame` helpers
   directly.
6. **`std::collections::HashMap::new()` is a `const fn` in the
   workspace's Rust toolchain.** Stable since 1.83. If the project's
   minimum-supported version is below 1.83, fall back to `once_cell::sync::Lazy`
   wrapping (already a transitive dep via bevy). Impl agent verifies
   at build time.
7. **The indirection-table mirror on `StreamingExtractRender`
   (`window_indirection: Vec<u32>` at `noise_dispatch.rs:289-292`) is
   up-to-date at producer time.** Populated at
   `noise_dispatch.rs:631` from `residency.window.indirection_buffer()`.
   The producer reads the mirror inside `pop_admissions_batch_indirection_validated`;
   `upload_window_indirection` (`noise_dispatch.rs:661-679`) writes the
   GPU buffer from the same mirror. The mirror is the canonical
   render-world view of "which slot is bound to which window-local
   pos right now"; the producer can rely on it to soft-revalidate
   `(slot, gen)` candidates.
8. **Generation `u32` overflow is impossibly distant.** Same analysis
   as v1's `10-consolidated-fix.md` § Assumptions: at a pessimistic
   60 fps × 32 X-slab slots churning every frame, 2^32 / 32 ≈ 24 days
   of continuous full-slab rebinds. Real workloads do not approach
   this in years. If wrap occurs, the worst case is one slot
   accepting a coincidentally-matched stale ACK (1 / 2^32 chance);
   self-corrects on next teleport. Documented as future-non-issue.
9. **The producer's 11 early-return paths at `mod.rs:3128-3175` remain
   semantically the same.** When ANY guard fires (e.g. pipelines not
   yet compiled), the producer doesn't pop from the queue this
   frame. The queue retains its entries; the next render frame that
   passes all guards drains as usual. This is desirable — no
   admissions are lost just because a single frame had an unready
   GPU resource.
10. **No new dependencies required.** `std::sync::Mutex`, `std::collections::HashMap`,
    `std::mem::take` are all stdlib. No new crate.
11. **The composition tests' new "main 2× render" trace is sufficient
    to pin the cadence invariant.** A more thorough harness would
    randomise the ratio; the explicit 2:1 case is the production
    reproduction. If a future random-cadence sweep finds additional
    bugs they're separately tracked.

## Gate-side change (Q7 detail)

The gate change at `farlands_walkback.rs:707-716` is INDEPENDENT of
the rate-cap fix:

- **The rate-cap fix alone fixes**: walkback-identity SSIM checks
  (rows 1-4 in the v1 results). Each distance's `SettleAtSpawnBack`
  reaches the predicate cleanly under v2's correct 4-per-frame
  dispatch rate; `03-spawn-after-walkback.png` matches
  `01-spawn-initial.png` per distance (the per-distance walkback
  works).
- **The gate change alone fixes**: cold-start determinism SSIM
  checks (rows 5-10 in the v1 results). Each distance's
  `01-spawn-initial` runs from a fresh cold-start under
  `InitialWarmup`, decoupling the captures from the prior
  distance's teleport sequence.

Together, all 10 SSIM checks pass.

**Quantitative analytical floor for `dispatched_once → 512` after
teleport-back under v2:**

- Slots evicted on teleport-back to spawn: up to 512 (if camera was
  far enough that the entire window shifted; worst case at
  dist-50M).
- Slots admitted: up to 512 (the same camera-near segments enter the
  new window).
- Rate (v2): 4 per render frame.
- Render-vs-main ratio: 1:1 in steady-state, 2:1 in pipelined
  worst-case. v2 is correct under either; the floor is 4 per
  render frame regardless.
- Frames to drain: 512 / 4 = 128 frames per the rate gate. Plus
  4 stable ticks for the settle predicate. Plus ~1 ACK
  round-trip. Floor: ~133 frames at 60 fps = 2.2 seconds.

`FARLANDS_SETTLE_MAX_TICKS = 1800` (line 119) covers this 13.5×.
`FARLANDS_WARMUP_TICKS = 1800` (line 110) covers the per-distance
re-entry the SAME budget. Both budgets are wall-clock fail-safes;
the predicate-driven exit at ~133 frames is the typical path.

The gate change keeps the gate's overall budget (4 distances ×
[InitialWarmup + 2× SettleAt + 2× TeleportShoot + 2× drain] ≈
4 × (133 + 133 + 16 + 16) × 4 = ~2200 frames) well under the gate's
outer `timeout 600 cargo run` budget. No `timeout` widening needed.

## Verification plan

For the impl agent to run:

1. **`timeout 600 cargo build --workspace`** — proves compilation.
   Expected: clean. Field additions on `StreamingExtractRender`
   (new `max_segments_per_frame: u32`) propagate via `Clone +
   Debug + Default` derive (already present at lines 252-253;
   field gets `0` from `Default::default()` then overwritten by
   the populated path at line 618).
2. **`timeout 600 cargo test --workspace --lib`** — runs all
   `composition_tests`. Expected:
   - The legacy six tests (`trace_cold_start_origin_stays_fixed_…`,
     `trace_post_cold_start_static_camera_…`,
     `trace_camera_x_plus_one_step_…`,
     `trace_partial_dispatch_ack_…`, `trace_diagonal_walk_…`,
     `trace_random_lcg_walk_…`) PASS via the 1:1 wrapper.
   - The v1 race regression `ack_for_rebound_slot_is_dropped_by_generation_guard`
     PASSES unchanged (the ACK path is untouched).
   - New test `main_frame_pushes_more_than_render_cap_overflow_carried`
     PASSES — proves the queue retains overflow.
   - New test `stale_admission_for_evicted_slot_dropped_by_revalidation`
     PASSES — proves push-helper drops stale gens.
   - New test `pop_admissions_batch_respects_cap` PASSES — N
     admissions in the queue, pop with cap=K returns min(N, K)
     entries, queue retains N-min(N,K).
   Expected unit-test count growth: 304 → 307 (three new tests).
3. **`timeout 600 cargo run --release --bin e2e_render --
   --gate farlands-walkback`** — the canonical verification surface
   per `CLAUDE.md`. The gate self-validates via SSIM (Phase 11);
   expected post-fix:
   - All 10 SSIM checks ≥ 0.9 (4 walkback-identity + 6 cold-start
     determinism).
   - Process exit code 0.
   - Gate output `e2e_render --gate farlands-walkback: SSIM
     verdict — 10/10 checks PASS`.
   Pre-fix: 0/10. Post-fix: 10/10 is the target.

**Post-fix SSIM expectations (analytical, not run):**

- Walkback identity per distance (rows 1-4): SSIM 0.95-0.99
  (genuinely-identical frames; the only difference is TAA history
  state, which converges in 4 stable ticks). Strongly above 0.9.
- Cold-start determinism cross-distance (rows 5-10): SSIM 0.95+
  for `dist-50000 vs dist-500000` (both well below the precision
  wall; the noise pattern at the spawn pose is the same), 0.9-0.95
  for pairs involving dist-5M (precision aliasing at octave 3 is
  visible but the gross structure matches), and a known-degraded
  case for pairs involving dist-50M where the precision wall makes
  the spawn-pose noise itself slightly different from the pose at
  lower distances. The dist-50M case is the PRECISION bug (Q2 of
  `09-diagnosis-v3-walkback.md`, out of scope per the brief); if
  the dist-50M-paired checks fall below 0.9 post-v2-fix, that is
  the PRECISION-wall-onset SSIM evidence the user already knows
  about and is separately tracked.

If any check below 0.9 post-fix is NOT a dist-50M-pair, that is a
real regression; the impl agent escalates.

**No `cargo run --release --bin bevy-naadf` smokes** per `CLAUDE.md`
binding — the user does the live visual check.

**New unit tests to add (impl agent):**

In `crates/bevy_naadf/src/streaming/composition_tests.rs`:

1. `main_frame_pushes_more_than_render_cap_overflow_carried` — proves
   queue retains overflow.
2. `stale_admission_for_evicted_slot_dropped_by_revalidation` — proves
   push-time drop-older-gens consolidation.
3. `pop_admissions_batch_respects_cap` — proves pop cap.

Cumulative: 304 + 3 = 307 lib tests post-impl. `cargo test
--workspace --lib` PASS is the verification.

## Risk & escalation

**Risk verdict: low — proceed to a single `general-purpose` impl
agent.**

Rationale:

- The v2 design reuses the Phase-2.13 cross-world accumulator pattern
  verbatim (`PENDING_CLEAR_ON_BIND_SLOTS` is the proven prior; the
  new `PENDING_ADMISSIONS` is a direct sibling with a `HashMap` value
  type instead of `Vec`). No new architectural patterns introduced.
- The race walk in Q6 is exhaustive and the chosen safety mechanisms
  (push-time gen consolidation + pop-time indirection revalidation +
  the v1 hard revalidation at apply_dispatch_acks) are layered;
  any single failure does not produce visible corruption.
- The composition-tests refactor is mechanical (split a function in
  two; legacy callers get a wrapper). Low risk of breaking the
  existing test suite.
- The gate-side change is a one-token edit (`SettleAtSpawn` →
  `InitialWarmup`).
- The SSIM gate is the deterministic verification surface (Phase
  11). 10/10 PASS is binary go/no-go.

**Items that could elevate risk (mitigated):**

- `std::collections::HashMap::new()` const-ness: if the workspace's
  toolchain pre-dates 1.83 the impl falls back to `once_cell::sync::Lazy`;
  impl agent verifies at first build.
- The new `max_segments_per_frame` field on `StreamingExtractRender`
  needs `Default` impl alignment; the existing `Default for
  StreamingExtractRender` at lines 349-371 adds one line for the
  new field (e.g. `max_segments_per_frame: 4`). Trivial.
- The producer node's new `pop_admissions_batch_indirection_validated`
  call needs access to `streaming_extract.max_segments_per_frame`
  AND the indirection mirror — both available on the existing
  `Res<StreamingExtractRender>` borrow already used in the producer
  (`mod.rs:3156`). No new query parameters.

**No pre-impl `delegate-reviewer` dispatch recommended.** The
v1-fix's Independent review pattern (in `10-consolidated-fix.md` §
Independent review) is sufficient self-review precedent; the impl
agent's own adversarial check at impl time covers the same surface.

**Post-impl SSIM gate IS the reviewer** — running the SSIM gate
post-impl gives 10/10 PASS / FAIL with deterministic exit code. If
PASS, sign off. If FAIL, the agent investigates the specific check
that failed (typically a precision-bug pair involving dist-50M)
and escalates only if a non-precision check below 0.9 surfaces.

**Verdict for the orchestrator: single `general-purpose` impl
agent is the right next step. The implementation is
mechanical-after-design and the SSIM gate is the post-impl
verification.**
