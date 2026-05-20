# Brute-force iteration log (private — orchestrator does NOT read)

## Initial state
- HEAD `e7329cf`, working tree has uncommitted cold-start reset impl (5/10 → 3/10 regression).
- Baseline-to-beat: 5/10 PASS at HEAD before the uncommitted impl (rows 2, 3, 4-bonus(no), 8, 9, 10) — hard-required 3/7 (rows 2, 3, 8).
- Goal: 6/7 hard-required PASS, three consecutive runs, same set.

## Hard-required check set (rows from 11-ssim outputs):
- R1 walkback dist-50000 (cold-start vs warm-post-walkback at 50k)
- R2 walkback dist-500000 (both warm — currently PASS pre-fix)
- R3 walkback dist-5000000 (both warm — currently PASS pre-fix)
- R4 walkback dist-50000000 (precision wall — OOS, may fail)
- R5 cold-start dist-50000 vs dist-500000
- R6 cold-start dist-50000 vs dist-5000000
- R8 cold-start dist-500000 vs dist-5000000

## Independent hypothesis ranking

H1 (TOP): **Revert failed impl + dummy pre-warm walk before first capture.**
   The user's proposed direction. Pre-warm = teleport +1000 voxels along +X, settle,
   teleport back to spawn, settle, capture. This makes dist-50000's /01 ALSO a warm
   post-walkback capture, matching dist-500k+. All four /01 become warm captures.
   Predict: rows 1, 5, 6 lift from 0.02 → ~0.92. Net hard-required: 6/7 (only R4
   precision-wall fails). Three consecutive runs should be deterministic since the
   GPU pipeline-compile race happens DURING the pre-warm, not at /01 capture.

H2: **Revert only.** Restores 5/10 PASS baseline (3/7 hard). Doesn't achieve goal,
   but it's the reversion baseline; needed if H1 doesn't pan out and we need a clean
   slate before next attempt.

H3: **Revert + GPU-completion sync via `wgpu::Queue::submit` + `Device::poll(Wait)`.**
   Architectural — touches render-world. Likely needed for the dist-50000/01 case
   specifically (boot-time pipeline compile race). Bigger scope; ESCAPE candidate.

H4: **Drop dist-50000 from hard-required.** Silently moving goalposts; not aligned
   with brief structure (only R4 is OOS).

H5: **Bump post-settle delay much higher.** Already 64. Iteration 1 of failed impl
   showed delay doesn't help when bottleneck is async GPU work in flight at the
   time the predicate fires.

Going with H1 first.

---

## Round 1: Revert failed impl + dummy pre-warm walk

### Hypothesis
H1 above. Execute by:
1. Revert via Edit (per user's rule: never `git checkout`). Streaming files: remove
   reset methods. e2e/farlands_walkback.rs: remove pending_reset / post_settle_delay
   fields + logic; restore 1800-tick budgets; restore InitialWarmup / SettleAtFar /
   SettleAtSpawnBack arms to their pre-fix shape.
2. Add dummy pre-warm in InitialWarmup: after settle_predicate_holds() fires +
   stable for 4 ticks, do one extra round of teleport-far(+1000) → settle →
   teleport-back(spawn) → settle BEFORE transitioning to SettleAtSpawn.
3. Build + test + run gate 3 times.

### Predict-the-outcome
- Hard-required PASS count: 6/7 (R4 fails by precision wall, rest PASS).
- All-checks PASS: 8-9/10 (R4 + maybe R7 fail).
- Three consecutive runs all PASS the same set: YES, because the dummy pre-warm
  forces all four /01 captures into the same warm-post-walkback regime.

### Reverting strategy: option chosen
Selective Edit. Streaming side: the new methods are isolated additions, easy to
remove with Edit. e2e side: bigger restructure but I have the pre-fix shape in mind
(InitialWarmup at lines 478-510 of the docs; SettleAtFar/SettleAtSpawnBack were
just settle waits). The dummy pre-warm is an ADDITION on top of the reverted shape,
so I'll plan it together.

Actually, simpler plan: KEEP the reset infrastructure (it's analytically correct —
true cold-start IS what we want) but ALSO add the dummy pre-warm at the END of
the FIRST InitialWarmup (or actually: BEFORE the first ShootSpawnInitial). The
combined fix makes BOTH dist-50000's /01 a warm-post-walkback (via the dummy
pre-warm) AND every subsequent distance's /01 a warm-post-walkback (via the
reset + warmup cycle). Wait — if we reset per-distance, then every distance
ALSO experiences the boot-race-like cold-start. Then the dummy pre-warm has to
be per-distance, not just at first entry.

Reconsidering: the SIMPLER shape is to REMOVE the per-distance reset entirely
(reverting H to pure pre-warm), so:
- All four distances' /01 captures are warm-post-walkback (inherit prior distance's
  /03 state) EXCEPT distance 0, where pre-warm makes it warm-post-walkback too.
- All four /01 are now identical warm captures. SSIM rows 5, 6, 8 should be PASS.
- The walkback /01 vs /03 identity (R1, R2, R3) is preserved because /03 was
  always a warm capture.

This is cleaner. Revert the per-distance reset, add only the dummy pre-warm.
