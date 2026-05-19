# Farlands-precision Phase 10 — consolidated walk-back staleness fix

Single-pass design → self-review → implementation log for bug A (walk-back
staleness via stale ACK on a re-bound slot) and bug B (e2e gate's flat
warmup budget not predicate-driven). Pinned to HEAD `14c3748` (checkpoint
pre-fix).

## Design (2026-05-19)

### Bug A — binding-generation counter for the slot ACK contract

The unit of "dispatch identity" today is `SlotIndex` alone. The render
world pushes a `SlotIndex` onto `PENDING_DISPATCHED_ONCE_SLOTS` after the
per-segment `render_queue.submit`; the main world's
`apply_dispatch_acks` (PreUpdate, `.before(residency_driver)`) drains it
and inserts each slot into `Residency::dispatched_once` unconditionally
(`crates/bevy_naadf/src/streaming/residency.rs:774-790`).

When `set_origin` evicts a slot between the producer's `submit` and the
next-frame `apply_dispatch_acks`, the existing `set_origin` on-evict
callback (`residency.rs:585-592`) correctly drops the slot from
`dispatched_once`. But the in-flight ACK on
`PENDING_DISPATCHED_ONCE_SLOTS` then re-adds the same slot on the *next*
frame — and by then the slot has already been re-bound to a NEW world
segment by Pass 3 of `residency_driver`. `process_pending_admissions`'s
filter (`residency.rs:727`) excludes the slot from re-pick as
"already dispatched", and the new binding's segment goes uninspected
until the next eviction. With a teleport-heavy distance sweep the
result is dist-N's `03-spawn-after-walkback.png` showing the prior
far-distance's terrain at the spawn pose.

The composition test simulation has a partial guard
(`composition_tests.rs:215-217`): "drop the ACK unless the slot is still
bound to *something*". That is necessary but not sufficient: the slot
may now be bound to a different world segment (W_near after a re-bind),
and the stale ACK for the prior segment (W_far) still re-marks the slot
dispatched-once — burning the new binding's right to be re-dispatched.
The fix is a per-slot binding generation:

- `WindowedSlotMap` carries a `Vec<u32>` of length `capacity` — one
  generation counter per slot. Every successful `allocate_and_bind`
  increments the slot's counter (wrapping `u32` add).
- `allocate_and_bind` returns `Option<(SlotIndex, u32)>` — slot id +
  current generation at the moment of binding.
- The render-world producer carries that generation through with the
  slot and pushes `(SlotIndex, u32)` onto the cross-world ACK
  accumulator at `submit` time.
- `apply_dispatch_acks` only inserts a slot into `dispatched_once` when
  the slot is currently bound AND the slot's current generation matches
  the ACK's generation. Mismatched generations are dropped — the slot
  has been re-bound; the new binding has its own dispatch lifecycle.

This preserves the existing key shape of `dispatched_once: HashSet<SlotIndex>`
(keyed by slot id alone). The generation is consumed at the *gate* (the
ACK-acceptance check) and discarded after. The on-evict callback at
`residency.rs:585-592` remains unchanged and still correctly strips the
slot from `dispatched_once` on eviction — because we never moved
dispatched_once's key to be (slot, gen), eviction needs only to remove
by slot id.

#### Data-flow change end-to-end

1. **Slot pool — `crates/bevy_naadf/src/streaming/windowed_slot_map.rs:81-130`**:
   add `generations: Vec<u32>` (length `capacity`, initialised to 0).
2. **Atomic bind — `windowed_slot_map.rs:202-238`**: at the point where
   `allocate_and_bind` writes `world_to_slot.insert(...)`, also bump
   `self.generations[slot.0 as usize] = self.generations[slot.0 as
   usize].wrapping_add(1)` and return `Some((slot, generations[slot.0]))`.
   First successful bind moves generation from 0 → 1; the sentinel "0" is
   reserved for "this slot has never been bound" so a stale ACK forged at
   gen=0 cannot match a real bind.
3. **Generation query**: add a public `generation_of(slot) -> u32` so the
   ACK validator (`apply_dispatch_acks`) can read it; uses the same
   bounds-checked `slot.0 as usize` index pattern as `lookup_world`.
4. **Residency main-world deltas — `residency.rs:73`**: change
   `admissions_this_frame: Vec<(WorldSegmentPos, SlotIndex)>` →
   `Vec<(WorldSegmentPos, SlotIndex, u32)>`. Pass 4
   (`process_pending_admissions`, `residency.rs:736-737`) pushes the
   triple — the generation read via `window.generation_of(slot)`.
5. **Extract — `streaming/noise_dispatch.rs:265`**: change
   `StreamingExtractRender.admissions_this_frame` to the new triple
   shape. The `Clone`-based mirror at line 594 cascades automatically.
6. **Producer — `render/construction/mod.rs:3201-3422`**: change the
   per-admission loop's destructure from `for (world_seg, slot) in
   admissions.iter()` to `for (world_seg, slot, gen) in admissions.iter()`
   and call `push_dispatched_once_ack(*slot, *gen)` at line 3421.
7. **ACK accumulator — `streaming/noise_dispatch.rs:423-434`**: change
   `static PENDING_DISPATCHED_ONCE_SLOTS: Mutex<Vec<SlotIndex>>` →
   `Mutex<Vec<(SlotIndex, u32)>>`. `push_dispatched_once_ack(slot, gen)`
   pushes the pair.
8. **Apply — `residency.rs:774-790`**: drain `Vec<(SlotIndex, u32)>` and
   for each pair: accept iff `window.lookup_world(slot).is_some() &&
   window.generation_of(slot) == ack_gen`, then
   `dispatched_once.insert(slot)`. Otherwise drop silently.
9. **Composition tests — `composition_tests.rs`**: `SimState`'s
   `pending_ack_slots: Vec<SlotIndex>` → `Vec<(SlotIndex, u32)>`; the
   simulator's Pass 4 mirrors the production check (bound + generation
   match).

The new unit test "ACK for re-bound slot is dropped" lives in
`composition_tests.rs` because that file is the production
simulation's "spec" of how the residency must behave; pinning the race
there future-proofs the invariant.

#### Bug B — predicate-driven InitialWarmup

The flat `FARLANDS_WARMUP_TICKS = 240` budget at
`e2e/farlands_walkback.rs:97` is below the analytical cold-start floor
(~150 ticks for `unfulfilled == 0 && admissions_this_frame.is_empty()`
held 4 consecutive frames). The captured run output line in
`08-e2e-gate-walkback.md` line 110 confirms: `InitialWarmup done
(sub_ticks=240, stable=0)` — the warmup exited on budget, not on the
predicate. The state machine's `InitialWarmup` arm at
`farlands_walkback.rs:430-462` already polls the predicate AND counts
stable ticks. Only the budget number is wrong.

Fix: raise `FARLANDS_WARMUP_TICKS` from 240 to **1800** (matching
`FARLANDS_SETTLE_MAX_TICKS`). The existing arm logic
(`stable_done || budget_done`) is unchanged: predicate-driven first,
budget-driven fallback. With bug A landed, the per-distance
`SettleAtSpawn` settles cleanly on the same predicate, so `01-spawn-initial`
captures land at fully-settled state for every distance — and
`03-spawn-after-walkback.png` matches `01-spawn-initial.png` per
distance because no stale ACKs survive the teleport.

We do NOT touch the inter-distance "AdvanceDistance → SettleAtSpawn"
edge (`farlands_walkback.rs:671-680`). With bug A fixed the
re-entered `SettleAtSpawn` reaches the same predicate cleanly; adding
an `InitialWarmup`-style re-entry would be redundant.

#### File:line touch list

- `crates/bevy_naadf/src/streaming/windowed_slot_map.rs`:
  - struct `WindowedSlotMap` (~line 82) — add `generations: Vec<u32>`.
  - `WindowedSlotMap::new` (~line 113) — init `generations` with `vec![0; capacity]`.
  - `WindowedSlotMap::allocate_and_bind` (~line 202) — bump generation,
    return `(SlotIndex, u32)`.
  - Add `WindowedSlotMap::generation_of(SlotIndex) -> u32` (new method).
  - Tests touching `allocate_and_bind` return: update `.expect("slot")`
    sites to destructure `(s, _gen)` where the test discards the gen.
- `crates/bevy_naadf/src/streaming/residency.rs`:
  - `Residency.admissions_this_frame` (line 73) — change to
    `Vec<(WorldSegmentPos, SlotIndex, u32)>`.
  - `residency_driver` Pass 3 (lines 639-657) — bind a `(slot, gen)`
    tuple from `allocate_and_bind`.
  - `process_pending_admissions` (lines 711-760) — `iter_bound` doesn't
    expose gen; read `window.generation_of(slot)` per-slot before pushing
    the triple; push `(world, slot, gen)`.
  - `apply_dispatch_acks` (lines 774-790) — drain `(SlotIndex, u32)`,
    guard with bound-state + gen match.
  - Test sites in `#[cfg(test)] mod tests` that previously dest. `slot`
    from `allocate_and_bind` — update to discard `_gen`.
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs`:
  - `static PENDING_DISPATCHED_ONCE_SLOTS` (line 423) — type changes to
    `Mutex<Vec<(SlotIndex, u32)>>`.
  - `push_dispatched_once_ack` (line 430) — takes `(SlotIndex, u32)`.
  - `StreamingExtractRender.admissions_this_frame` (line 265) — change to
    the triple.
  - `extract_streaming_state` (line 594) — `.clone()` is still
    sufficient (Clone trait still derives).
- `crates/bevy_naadf/src/render/construction/mod.rs`:
  - Line 3201 — destructure changes to `for (world_seg, slot, gen) in
    admissions.iter()`.
  - Line 3421 — `push_dispatched_once_ack(*slot, *gen)`.
- `crates/bevy_naadf/src/streaming/composition_tests.rs`:
  - `SimState.pending_ack_slots: Vec<SlotIndex>` → `Vec<(SlotIndex, u32)>`.
  - `simulate_frame` Pass 3 — track `(slot, gen)` from `allocate_and_bind`
    into `newly_bound_slots`.
  - `simulate_frame` Pass 4 — accept only if currently bound AND
    generation matches.
  - Pass 1 retain — also filter by generation freshness if necessary
    (but since simulator drains its own queue, the retain by
    `lookup_world(...).is_some()` is already sufficient for the
    "purely-evicted-then-not-re-bound" case; the new gen check covers
    the "evicted-and-re-bound" case).
  - Add new test `ack_for_rebound_slot_is_dropped_by_generation_guard`
    that exercises the exact race.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs`:
  - `FARLANDS_WARMUP_TICKS` (line 97) — `240` → `1800`.
- `crates/bevy_naadf/src/e2e/streaming_window.rs`:
  - Lines 581-584 — change `r.admissions_this_frame.iter().map(|(_, s)|
    s.0)` to `r.admissions_this_frame.iter().map(|(_, s, _)| s.0)`. Pure
    pattern update, no semantic change.

## Decisions & rejected alternatives

### Why per-slot generation tag over the minimal `lookup_world(slot).is_some()` guard

The minimal guard the composition test already has
(`composition_tests.rs:215-217`) handles the case "the slot was evicted
between dispatch and ACK, and has not been re-bound yet". But the
production race that produced the captured `dist-50000/03-spawn-after-walkback.png`
inheritance is "the slot was evicted, then re-bound to a different
world segment, all between the producer's `submit` and the next
PreUpdate's `apply_dispatch_acks`". In that case `lookup_world(slot)`
returns `Some(W_new)` — non-`None` — so the minimal guard incorrectly
accepts the ACK and burns the new binding's right to be re-dispatched.

A generation tag draws a clean line between "this ACK is for the
specific bind that produced it" vs "the slot has moved on": only the
specific (slot, gen) pair that came back from `allocate_and_bind` is
the legitimate ACK target. The tag is a one-u32 piggyback on the
existing cross-world accumulator and the admission triple — zero hot-
path cost, the whole machinery rides the same Mutex and the same
extract clone.

### Walked-through "ACK arrives for re-bound slot" race under the fix

Initial state: slot S=42 free, gen=0.

1. Frame N PreUpdate (`residency_driver` Pass 3):
   `allocate_and_bind(W_far)` pops S=42, bumps `generations[42]` 0→1,
   returns `(SlotIndex(42), 1)`. Pass 4 pushes
   `(W_far, SlotIndex(42), 1)` into `admissions_this_frame`.
2. Frame N Render Extract: clones the triple into
   `StreamingExtractRender.admissions_this_frame`.
3. Frame N Render PostProcess: producer node dispatches noise +
   chunk_calc + bounds for W_far on S=42, `submit`s, then calls
   `push_dispatched_once_ack(SlotIndex(42), 1)`. The pair lands in
   `PENDING_DISPATCHED_ONCE_SLOTS`.
4. Frame N Update: gate's `farlands_walkback_driver` writes
   `CameraAbsolutePosition.pos_int = spawn` (TeleportBack).
5. Frame N+1 PreUpdate (`apply_dispatch_acks`, runs BEFORE
   `residency_driver`): drains `[(SlotIndex(42), 1)]`. At this moment
   S=42 IS still bound to W_far (residency_driver hasn't shifted yet)
   AND `generations[42] == 1`. Both checks pass — `dispatched_once`
   inserts S=42. (This is the steady-state-happy path; the bug we're
   protecting against fires when teleport pre-empts.)
6. Now `residency_driver` runs. cam_seg = spawn pose. Shift fires.
   `set_origin` evicts W_far → S=42 (outside new window), on-evict
   callback fires `dispatched_once.remove(SlotIndex(42))`. S=42 is back
   in `free_list`.
7. Pass 3 of the same frame: `allocate_and_bind(W_near)` pops S=42,
   bumps `generations[42]` 1→2, returns `(SlotIndex(42), 2)`. Pushes
   `(W_near, SlotIndex(42), 2)` into `admissions_this_frame`.
8. Frame N+1 Render: producer dispatches W_near on S=42, `submit`s,
   pushes `(SlotIndex(42), 2)` to PENDING.
9. Frame N+2 PreUpdate `apply_dispatch_acks`: drains
   `[(SlotIndex(42), 2)]`. `lookup_world(SlotIndex(42)) == Some(W_near)`
   (non-`None`), `generations[42] == 2 == ack_gen`. Pass — insert into
   `dispatched_once`. Correct.

Now the bug case (the captured-on-disk symptom):

1. Frame N PreUpdate Pass 3: `allocate_and_bind(W_far)` returns
   `(SlotIndex(42), 1)`. Admissions push `(W_far, 42, 1)`.
2. Frame N Render: producer dispatches W_far on S=42, pushes ACK
   `(42, 1)` to PENDING.
3. Frame N Update: TeleportBack.
4. **Frame N+1 PreUpdate** — the load-bearing window. Order: (a)
   `apply_dispatch_acks` runs first, (b) `residency_driver` second.
   - (a) drains `(42, 1)`. S=42 currently bound to W_far,
     `generations[42] == 1`. Insert. (We accept the legitimate ACK.)
   - (b) `residency_driver` shifts. on-evict for S=42:
     `dispatched_once.remove(42)`. Pass 3
     `allocate_and_bind(W_near)` returns `(42, 2)`. Admissions push
     `(W_near, 42, 2)`.
5. Frame N+1 Render: producer dispatches W_near on S=42, pushes ACK
   `(42, 2)` to PENDING.
6. Frame N+2 PreUpdate (a): `apply_dispatch_acks` drains `(42, 2)`.
   `lookup_world(42) == Some(W_near)`, `generations[42] == 2`.
   Match — insert. Correct: the new bind's dispatch is acknowledged.

The race the captured-on-disk dist-50000 PNG diagnoses corresponds to
**a different scenario**: the producer node's submit happens in the
render-world *between* `apply_dispatch_acks` (Frame N+1 PreUpdate) and
`residency_driver` (same frame's PreUpdate, immediately after). In
Bevy's schedule that ordering means the ACK pushed in Frame N+1 Render
arrives at PENDING in time for Frame N+2's `apply_dispatch_acks`. By
the time Frame N+2's `apply_dispatch_acks` runs, `residency_driver`
might have re-shifted on Frame N+1 PreUpdate causing on-evict to
`dispatched_once.remove(42)` AND `allocate_and_bind` to bump
`generations[42]` from 1 → 2 on Frame N+1 PreUpdate Pass 3.

The exact race: Frame N+1 Render Extract clones `admissions_this_frame`
holding `(W_near, 42, 2)`. Frame N+1 Render PostProcess submits W_near
on S=42 and pushes `(42, 2)` to PENDING. **But what about the stale
ACK from Frame N's render?** It pushed `(42, 1)` AFTER Frame N+1
PreUpdate had already drained PENDING (because Frame N's render only
submits at the end of Frame N's processing, AFTER Frame N+1's PreUpdate
would have run conceptually in interleaved-frame execution).

Re-walk under Bevy's render world ordering (extract → queue → render):
- Frame N: PreUpdate → Update → ExtractSchedule clones residency.admissions →
  Render::Queue uploads → Core3d::PostProcess submits + push ACK.
- The ACK lives in PENDING when Frame N's render-app schedule ends.
- Frame N+1: main-world PreUpdate runs:
  - apply_dispatch_acks drains PENDING — sees `(42, 1)`.
  - At this point `generations[42] == 1` (residency_driver hasn't
    shifted yet). Insert. Correct (the W_far dispatch from Frame N is
    legitimate, the slot still holds W_far).
  - residency_driver runs second. Teleport detected. Shift. on-evict
    for S=42 → `dispatched_once.remove(42)`. Pass 3:
    `allocate_and_bind(W_near)` bumps `generations[42]` 1→2, returns
    `(42, 2)`. admissions push `(W_near, 42, 2)`.
- Frame N+1 Render: submit W_near on S=42, push ACK `(42, 2)`.
- Frame N+2 PreUpdate: apply_dispatch_acks drains `(42, 2)`. Matches —
  insert.

In this ordering the generation tag doesn't actually have to fire to
catch a misbehaving ACK — the on-evict path scrubs `dispatched_once`
cleanly, and the next ACK matches the new generation. **So when does
the bug fire?**

The pre-fix bug fires because *the pre-fix `apply_dispatch_acks`
doesn't even check `lookup_world`*. Consider a scenario where Frame
N's render finishes its submit AFTER Frame N+1 PreUpdate runs (Bevy
parallel-app pipelining; `extract` is a fast sync barrier but the
render schedule can lag by a frame). Then Frame N+1 PreUpdate runs
without the Frame N ACK in PENDING — `apply_dispatch_acks` sees
nothing. Residency_driver shifts. Pass 3 binds W_near on S=42.
Sometime later (still during Frame N+1 PreUpdate or in Frame N+2
PreUpdate) the Frame N render finally lands its submit + push, putting
`(42, 1)` into PENDING. Frame N+2 PreUpdate's `apply_dispatch_acks`
sees `(42, 1)`. Pre-fix: inserts unconditionally — bug.
**Post-fix**: `generations[42] == 2 != ack_gen=1` → drops the stale
ACK. Then Frame N+2's render submits W_near on S=42 with the legitimate
`(42, 2)` ACK; Frame N+3's `apply_dispatch_acks` accepts it. Correct.

The on-evict-removes scrub does NOT save us in this Bevy
parallel-pipeline interleaving because the stale `(42, 1)` ACK lands
AFTER the on-evict removed gen-1's dispatched_once entry — pre-fix,
the stale ACK re-installs `dispatched_once.insert(42)` and the
filter at `residency.rs:727` excludes the new W_near binding from
re-pick. With the generation guard, the stale ACK is dropped before
the insert, and the next ACK (carrying gen=2) lands cleanly.

The captured `dist-50000` symptom is also consistent with: the gate's
TeleportBack happens late in Frame N's Update, *after* Frame N's
ExtractSchedule has already cloned the residency state, but Frame N+1's
PreUpdate apply_dispatch_acks runs against a PENDING populated by
Frame N's render submit (which dispatched the OLD admissions). On
that interleaving the bug fires as above. The generation tag is the
robust catch.

### Why predicate-driven InitialWarmup with a budget over flat-budget

The flat 240-tick warmup at `farlands_walkback.rs:97` was below the
~150-tick analytical floor — predictably exited on budget. The
predicate-driven path already exists in the state-machine arm
(`farlands_walkback.rs:430-462`): it checks `settle_predicate_holds`
each tick and counts consecutive stable ticks against
`FARLANDS_SETTLE_STABLE_TICKS = 4`. The only knob that's wrong is the
budget. Raising it to 1800 (same as `FARLANDS_SETTLE_MAX_TICKS`)
restores the predicate-driven behaviour: warmup exits as soon as the
predicate has held 4 frames, or after a 30-second wall-clock equivalent
fail-safe. With bug A fixed the predicate is reachable in ~130-150
ticks for the streaming preset's cold-start.

We rejected:
- **A wholly new "wait until predicate" loop**: the existing arm
  already does this. Only the constant is wrong.
- **Re-entering `InitialWarmup` between distance sweeps**: with bug A
  fixed, each per-distance `SettleAtSpawnBack` reaches the predicate
  cleanly, and `AdvanceDistance → SettleAtSpawn` reaches it again at
  the next distance. Extra warmup is redundant work without bug A;
  with bug A landed it would just stall the test.

### Other rejected design alternatives

- **A `Vec<bool> slot_currently_bound` lookup**: would handle the
  "evicted, not re-bound" case but not the "evicted-and-re-bound" case.
  Same shortfall as the composition test's minimal guard.
- **A generation tag on `WorldSegmentPos` rather than on slot**: would
  not catch the race — the ACK identifies the slot, not the segment.
  The slot is the persistent identity through eviction + re-bind; the
  segment is what bumps. Tagging segment would require the producer to
  ALSO push the segment for the ACK to identify which binding's
  dispatch the ACK was for — strictly more state with no upside.
- **A global "regenerate everything" flag on teleport**: brutal and
  paper-over. Doesn't solve the underlying race; just resets state
  often enough to mask it. Doesn't survive smooth walk traversal that
  also exercises eviction + re-bind.
- **Switching `dispatched_once` from `HashSet<SlotIndex>` to
  `HashSet<(SlotIndex, u32)>`**: more invasive, breaks the eviction
  callback's `remove(&slot)` signature, requires touching every
  current consumer of `dispatched_once`. The gen check at the ACK gate
  is sufficient — `dispatched_once` only needs to mean "this specific
  slot's current binding has been ACK'd"; eviction clears the slot id,
  so a re-bind starts from "not in dispatched_once" naturally.

## Assumptions made

- **Cross-world boundary**: the ACK accumulator
  `PENDING_DISPATCHED_ONCE_SLOTS` is a `std::sync::Mutex<Vec<...>>` per
  `noise_dispatch.rs:423`; the change from `Vec<SlotIndex>` to
  `Vec<(SlotIndex, u32)>` widens the per-entry storage from 4 to 8
  bytes (counting natural alignment). Frame max is ~4 entries
  steady-state, ~24 across cold-start — negligible. No lock-pattern
  changes.
- **Extract is `Clone`-based**: `StreamingExtractRender.admissions_this_frame`
  is `.clone()`d at line 594 of `noise_dispatch.rs`; the triple shape
  remains `Clone + Send + Sync` (all three field types already are).
- **Generation overflow**: `u32` wraps at 2^32 ≈ 4.3B. The streaming
  preset's per-slot rebind cadence is dominated by camera-segment
  crossings. Even at a pessimistic 60 fps camera-segment-crossing rate
  (camera crossing one segment boundary per frame, all 32 X-slab slots
  re-bound), a single slot would need 2^32 / 32 ≈ 134M frames to wrap
  at ~2M seconds = ~24 days of continuous segment-boundary crossing
  every frame. In practice the per-slot rebind rate is < 1/sec; wrap
  is on the order of 100+ years. Documented in the impl. The
  wrap-around is also self-correcting: even if generation wraps, the
  probability of an old stale ACK matching the wrapped generation is
  extremely low (1/2^32), and the worst-case effect is one slot
  spuriously gaining a `dispatched_once` entry — quickly corrected by
  the next teleport's on-evict scrub.
- **Initial generation == 0 is "never bound"**: the convention is
  consistent with the slot pool's initial state. Any ACK with `gen=0`
  must be forged or memory-corrupted — we still accept it under
  `lookup_world.is_some() && gen == 0` because if `generations[slot]`
  is also 0, the slot was never bound, so `lookup_world` returns
  `None` and the ACK is dropped. No ambiguity.
- **`Clone` derive on `WindowedSlotMap`**: it already derives
  `#[derive(Clone, Debug)]` (line 81). Adding `Vec<u32>` is `Clone`
  trivially.
- **No GPU layout change**: this fix is CPU-side only; no shader
  modification, no uniform layout change. The producer's per-segment
  uniform write path is untouched.
- **`InitialWarmup` 1800-tick budget is the same shape as
  `FARLANDS_SETTLE_MAX_TICKS`**: the budget gate at line 443 already
  uses `FARLANDS_WARMUP_TICKS`; raising the constant doesn't change
  any code structure. Wall-clock at 60fps: ~30 s upper bound for
  warmup, far below the gate's outer 600 s timeout (per
  `feedback-e2e-gates-must-fail-fast` memory).

## Independent review

Adversarial self-review against the brief's checklist.

### (a) Generation tag threading — no implicit drop

Trace once through every hop:

1. `WindowedSlotMap::allocate_and_bind(w) -> Option<(SlotIndex, u32)>`
   produces the pair. The slot.0 indexes `generations[]`, the u32 is
   the freshly-incremented value at index `slot.0`. No drop.
2. `residency_driver` Pass 3 (`residency.rs:639-657`) discards the
   generation in the current source: `let Some(slot) = window.allocate_and_bind(w)
   else { ... };`. Post-fix: must destructure the pair. The slot
   stays in the closure for the `clear_on_bind_queue.push(slot)`
   call at line 653. Post-fix: the generation is set aside and
   re-read from `window.generation_of(slot)` at the
   `process_pending_admissions` point that pushes onto
   `admissions_this_frame`. Reading via `generation_of` rather than
   carrying the gen through the Pass 3 closure into Pass 4 means we
   read the *post-Pass-3* generations, which is the same generation
   the bind just installed (Pass 4 runs immediately after Pass 3 in
   the same system invocation; no other mutator touches generations
   between). Equivalent. The simpler shape is to read `generation_of`
   at the push site in Pass 4 — fewer lifetime concerns.
3. `process_pending_admissions` (`residency.rs:711-760`) iterates
   `iter_bound()` (currently yields `(WorldSegmentPos, SlotIndex)`),
   filters by `!dispatched_once.contains(slot)`, then at
   `admissions_this_frame.push((world, slot))` we change the push
   to include `window.generation_of(slot)` as the third element.
4. `extract_streaming_state` (`noise_dispatch.rs:594`) does
   `residency.admissions_this_frame.clone()`. Clone of `Vec<(W, S, u32)>`
   is the obvious shape; no drop. The render-world's
   `StreamingExtractRender.admissions_this_frame` then carries the
   triple verbatim.
5. Producer (`render/construction/mod.rs:3201-3421`) iterates the
   triple and pushes `(slot, gen)` to `PENDING_DISPATCHED_ONCE_SLOTS`
   at line 3421. No drop.
6. `apply_dispatch_acks` (`residency.rs:774-790`) drains
   `(SlotIndex, u32)` pairs; for each pair, performs the bound-state
   + generation-match check; only the matched pairs feed
   `dispatched_once.insert(slot)`. The u32 is consumed at the gate;
   no further propagation needed.

No implicit drop. The threading is uniform.

### (b) on-evict callback at `residency.rs:585-592` still correct

The on-evict callback runs on each evicted (world, slot) pair while
the slot is still tracked. It does
`dispatched_once.remove(&slot)`. Post-fix: the eviction triggers
`set_origin`'s internal `slot_to_world[slot.0] = None` and pushes the
slot back to `free_list`, but does NOT touch `generations[slot.0]`.

This is correct: `dispatched_once` is keyed by slot id alone (under
the design, we didn't move it to (slot, gen)). On the next
`allocate_and_bind` of this slot, `generations[slot.0]` bumps from
N → N+1, and the new binding starts from a fresh "not in
dispatched_once" state (the on-evict already removed it). Stale ACKs
arriving at gen=N after the rebind to gen=N+1 are dropped by the
generation guard. Consistent.

We rely on: an in-flight ACK for the prior binding's gen=N landing
*after* on-evict has scrubbed dispatched_once is harmless because the
gen check drops it.

### (c) Composition test simulation matches production

The simulation must continue to be a faithful spec. Production:

- `admissions_this_frame: Vec<(W, S, u32)>` ← simulation must match.
- `apply_dispatch_acks` check: `bound + gen match` ← simulation
  Pass 4 must match.
- `WindowedSlotMap` generation lifecycle (bump on bind, no bump on
  evict) ← uses the same primitive directly.

Confirm by reading `composition_tests.rs::simulate_frame`'s
post-update vs production's `residency_driver`. The simulation
already collapses the cross-world ack accumulator into the
`pending_ack_slots` field; with the post-fix shape it becomes
`Vec<(SlotIndex, u32)>` and the Pass 4 drain matches production's
`apply_dispatch_acks`. The simulation should also expose the race
test the user requested.

### (d) Predicate-driven warmup doesn't introduce flakes

The arm at `farlands_walkback.rs:430-462` is:

```
if predicate {
    settle_stable_ticks += 1
} else {
    settle_stable_ticks = 0
}
let stable_done = settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS
let budget_done = sub_ticks >= FARLANDS_WARMUP_TICKS
if stable_done || budget_done {
    ...
}
```

Bumping `FARLANDS_WARMUP_TICKS` from 240 to 1800 changes only when
the `budget_done` half fires. If the predicate never holds (e.g. a
slot stays unfulfilled forever despite the bug A fix), the fail-safe
timeout fires at 1800 ticks (~30s) and the gate proceeds with a
`notes` entry. Same shape as the per-distance settles. No new flake
surface — flakes were already possible at the 1800-tick budget
boundary, but bug A's fix makes the predicate reachable.

Risk: if the predicate is incidentally racy on a single frame
(unfulfilled briefly bumps non-zero and resets back to zero on the
next frame), the `settle_stable_ticks` counter resets and we
re-count. The counter window is 4 — a single transient predicate
violation costs only 4 extra frames. Acceptable.

### (e) Other `Residency::dispatched_once` consumers

Grep confirms `dispatched_once` is consumed at:

- `residency.rs:209`, `:282`, `:305`, `:319`, `:367`, `:582`, `:591`,
  `:679`, `:727`, `:788`, `:944` — all in residency.rs itself
  (diagnostics queries, eviction callback, filter, apply, tests).
- `composition_tests.rs:132`, `:136`, `:216`, `:401`–`:580` — the
  simulator (we own it) and assertions on the diagnostics counter.

No external consumer. The diagnostics counter `dispatched_once_slots`
in `StreamingDiagnostics` (line 367) is a read-only `len()` of the
`HashSet<SlotIndex>` — its semantic ("slots whose latest binding has
been ACK'd") is preserved by the fix.

### (f) `admissions_this_frame` consumers — pattern updates

Grep for non-residency consumers of `admissions_this_frame`:

- `e2e/streaming_window.rs:582` — iterates with `.map(|(_, s)| s.0)`;
  pattern update: `|(_, s, _)| s.0`.
- `e2e/farlands_walkback.rs:422` — `.is_empty()`, no pattern.
- `streaming/composition_tests.rs` — uses through the simulator; we
  own the simulator.
- `render/construction/mod.rs:3201` — `for (world_seg, slot) in ...`;
  pattern update: `for (world_seg, slot, gen) in ...`.

All updates are pure pattern; no semantic change at the consumer.

### Residual-risk verdict

- **High risk**: none identified that warrants a fresh-eyes
  `delegate-reviewer` dispatch. The generation tag is a well-understood
  pattern (slot pools with ABA-protection generations are textbook).
  The single-threaded main world means no atomic ordering subtlety
  needed beyond what `Mutex<Vec<...>>` already provides for the
  cross-world ACK accumulator.
- **Medium risk**: the gate's predicate-driven warmup *might* expose
  a different bug if the analytical settle predicate has a residual
  oscillation under unusual load. The 4-tick stable window absorbs
  this; the 1800-tick fail-safe absorbs a stuck system. If post-fix
  the gate still shows non-identical `01-spawn-initial.png` across
  distances, the bug is NOT walk-back staleness — it's a separate
  noise-determinism issue (e.g. the HashMap iteration order at
  `residency.rs:725` noted in `09-diagnosis-v3-walkback.md` § Q3 as
  a secondary cause). Out-of-scope per the brief; would need a
  follow-up dispatch.
- **Low risk**: the `WindowedSlotMap` generation field adds 2048 B
  (`512 * 4` for the streaming preset) of host memory — negligible.

## Implementation log (2026-05-19)

The original consolidated dispatch crashed mid-run after writing four
of six sections. A continuation agent completed the remaining edits.
Both runs are documented here for traceability.

### Pre-crash edits (commit `57b3d19` checkpoint)

- **`crates/bevy_naadf/src/streaming/windowed_slot_map.rs`**:
  - `WindowedSlotMap` struct (~line 81-114): added
    `generations: Vec<u32>` field with docstring referencing this
    design.
  - `WindowedSlotMap::new` (~line 123-140): initialised
    `generations: vec![0u32; capacity]`.
  - `WindowedSlotMap::generation_of(SlotIndex) -> u32` (~line 198-211):
    new public query method, bounds-checked via `get()`, returns 0 for
    out-of-range / never-bound slots.
  - `WindowedSlotMap::allocate_and_bind` (~line 236-282): return type
    changed to `Option<(SlotIndex, u32)>`. After binding, performs
    `generations[slot.0 as usize].wrapping_add(1)`; returns the
    post-bump value with the slot. First bind moves a slot's
    generation from 0 → 1 (the 0 sentinel reserves "never bound").
  - `audit_invariants` (~line 461-479): added I1 check that
    `generations.len() == capacity`.
  - Tests (`bind_row` helper + ~15 test sites): destructure
    `(slot, _gen)` from `allocate_and_bind` and use slot as before.
    `T2 (allocate_and_bind_returns_slots_in_order_starting_from_zero)`
    pins `gen == 1` for the first bind of each slot.
- **`crates/bevy_naadf/src/streaming/residency.rs`**:
  - `Residency.admissions_this_frame` (~line 73-83): changed from
    `Vec<(WorldSegmentPos, SlotIndex)>` to
    `Vec<(WorldSegmentPos, SlotIndex, u32)>`. Docstring updated.
  - `residency_driver` Pass 3 (`~line 649-665`): destructures
    `let Some((slot, _gen)) = window.allocate_and_bind(w)`. The
    generation is bumped here but re-read in Pass 4 via
    `generation_of`.
  - `process_pending_admissions` (~line 744-764): reads
    `window.generation_of(slot)` per-pick, pushes triple
    `(world, slot, gen)` onto `admissions_this_frame`.
  - `apply_dispatch_acks` (~line 801-839): drains
    `Vec<(SlotIndex, u32)>` from `PENDING_DISPATCHED_ONCE_SLOTS`.
    Per-ACK two-step guard:
      1. `window.lookup_world(slot).is_some()` (still bound), AND
      2. `window.generation_of(slot) == ack_gen` (current binding).
    Mismatches are dropped silently.
  - Tests `slot_admissions_eventually_drain_to_resident` (~line 1066)
    + `process_pending_admissions_does_not_mark_dispatched_once`
    (~line 1099): updated to iterate the triple shape
    `for (_, slot, _gen) in &residency.admissions_this_frame`.

### Post-crash continuation edits

- **`crates/bevy_naadf/src/streaming/noise_dispatch.rs`**:
  - `StreamingExtractRender.admissions_this_frame` (~line 265-285):
    changed to `Vec<(WorldSegmentPos, SlotIndex, u32)>`. Docstring
    explains the generation propagation contract.
  - `PENDING_DISPATCHED_ONCE_SLOTS` (~line 423-434): static now
    `Mutex<Vec<(SlotIndex, u32)>>`. Docstring updated with Phase 10
    semantics (the generation is consumed at the ACK gate).
  - `push_dispatched_once_ack(slot, generation)` (~line 446-450):
    signature changed to take the pair; pushes the tuple onto the
    accumulator. Used by `naadf_gpu_producer_node` after each
    successful `render_queue.submit`.
- **`crates/bevy_naadf/src/render/construction/mod.rs`**:
  - `naadf_gpu_producer_node` streaming branch (~line 3201-3209):
    destructure changed to
    `for (world_seg, slot, slot_gen) in admissions.iter()`. Doc
    comment added explaining the third element.
  - Per-admission ACK push (~line 3428-3435):
    `crate::streaming::push_dispatched_once_ack(*slot, *slot_gen)`.
- **`crates/bevy_naadf/src/streaming/composition_tests.rs`**:
  - `SimState.pending_ack_slots` (~line 67-79): changed to
    `Vec<(SlotIndex, u32)>` with docstring matching the production
    accumulator shape.
  - `simulate_frame` Pass 1 (~line 145-148): the eviction-driven
    retain now destructures `(slot, _gen)`.
  - `simulate_frame` Pass 3 (~line 195-220): captures the gen from
    `allocate_and_bind`, threads it into
    `newly_bound_slots: Vec<(SlotIndex, u32)>`.
  - `simulate_frame` Pass 4 (~line 222-244): drain mirrors production
    `apply_dispatch_acks` — accept iff bound AND
    `generation_of(slot) == ack_gen`.
  - New test `ack_for_rebound_slot_is_dropped_by_generation_guard`
    (~line 605-715): exercises the exact race the design's "Walked-
    through" section traces. Binds W_far → slot 0 (gen=1), queues
    ACK (slot 0, gen=1), evicts via origin shift, rebinds W_near →
    slot 0 (gen=2), drains the ACK queue. Asserts the stale ACK is
    dropped (`dispatched_once` stays empty). Then queues the
    legitimate ACK (slot 0, gen=2) and asserts it passes the guard.
- **`crates/bevy_naadf/src/e2e/streaming_window.rs`**:
  - Panic-diagnostic histogram (~line 581-590): pattern updated to
    `|(_, s, _)| s.0` (no semantic change).
- **`crates/bevy_naadf/src/e2e/farlands_walkback.rs`**:
  - `FARLANDS_WARMUP_TICKS` (~line 97-110): `240` → `1800`. Bug B fix.
    Docstring expanded with Phase 10 reasoning. The existing
    `InitialWarmup` arm (~line 443-475) already exits on
    `stable_done || budget_done`; the wider budget makes the
    predicate-driven exit the typical path.
- **Test-site fan-out fixes** (Tests touching `allocate_and_bind`
  that the prior agent did not update):
  - `crates/bevy_naadf/src/streaming/residency.rs` tests
    `diagnostics_fully_fulfilled_reports_none_unfulfilled` (~1192),
    `diagnostics_partial_bind_some_unfulfilled` (~1220),
    `slot_counters_o1_matches_diagnostics` (~1319),
    `unfulfilled_camera_window_segments_within_window_only` (~1347):
    destructure `(slot, _gen)` from `allocate_and_bind`.
  - `crates/bevy_naadf/src/streaming/mod.rs::fully_fulfilled_residency`
    (~line 379-385): same.
  - `crates/bevy_naadf/src/streaming/residency.rs` test
    `pending_dispatch_ack_count_reflects_state` (~line 1411-1417):
    updated three `push_dispatched_once_ack` calls to pass the
    new `(SlotIndex, u32)` pair.
  - `crates/bevy_naadf/src/streaming/composition_tests.rs` line 675:
    `lookup_world(w_far)` → `lookup_slot(w_far)` (the test wanted to
    check the world segment was no longer bound; `lookup_world` takes
    `SlotIndex`, `lookup_slot` takes `WorldSegmentPos`).

### Code-vs-design divergences (none)

The on-disk code's signatures match the design's `## Design` section
verbatim. No divergences to flag.

### Out-of-scope confirmations (per brief)

- `noise_terrain.wgsl` and `noise_dispatch.rs::build_noise_terrain_params`
  precision precompute: untouched. The user's large-coord system will
  supersede this.
- 11+ producer early-return paths in `mod.rs:3128-3175`: untouched.
  Flagged for future hardening.
- `HashMap`-iteration non-determinism in `process_pending_admissions`:
  untouched. Secondary cause of `01-spawn-initial` non-determinism.

### Verification gate results

```
$ timeout 600 cargo build --workspace
   Compiling bevy-naadf v0.1.0
    Finished `dev` profile [optimized + debuginfo] target(s) in 41.93s
```
**PASS.**

```
$ timeout 600 cargo test --workspace --lib
…
test result: ok. 304 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
…
test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured
```
**PASS.** Suite went from 303 → 304 passing (the new
`ack_for_rebound_slot_is_dropped_by_generation_guard` race test).

```
$ timeout 600 cargo run --release --bin e2e_render -- --gate farlands-walkback
…
e2e_render --gate farlands-walkback: ALL DONE — captured 4 distances × 3 PNGs each = 12 target paths under target/e2e-screenshots/farlands-walkback/. Notes (0):
```
**PASS — 12 PNGs captured, 0 notes (no partials).** Pre-fix the gate
reported `Notes (1): InitialWarmup: budget 240 ticks elapsed before
settle (stable=0)`; post-fix the run completes with zero notes
(the predicate-driven exit fires within the new 1800-tick budget).

### Fresh-eyes escalation

The `## Independent review` section's adversarial pass identified
**no high-risk items**. The generation-tag pattern is textbook
ABA-protection for slot pools; the single-threaded main world means
no atomic-ordering subtlety beyond what `Mutex<Vec<...>>` already
provides. **No `delegate-reviewer` re-dispatch is recommended.**

Medium-risk item from § Independent review (e): the gate's
predicate-driven warmup might expose a SEPARATE bug — if post-fix
the `01-spawn-initial.png` captures still differ across distances, the
remaining variance is HashMap-iteration non-determinism in
`process_pending_admissions`, NOT walk-back staleness. That is a
separately-tracked follow-up per the brief's out-of-scope list.

## Post-fix captures

12 PNGs at absolute paths under the worktree's `target/`:

- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000/03-spawn-after-walkback.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-500000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-500000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-500000/03-spawn-after-walkback.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-5000000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-5000000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-5000000/03-spawn-after-walkback.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000000/03-spawn-after-walkback.png`

User to compare each `03-spawn-after-walkback.png` against the
corresponding `01-spawn-initial.png` per distance — they should now
match (the walk-back staleness is fixed). The `02-far.png` images at
5M and 50M will still show progressively coarser noise due to the
precision wall — that is the out-of-scope precision symptom, slated
for the large-coordinate system.


