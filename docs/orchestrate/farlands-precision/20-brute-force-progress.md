# Brute-force iteration log (private — orchestrator does NOT read)

## Initial state
- HEAD `e7329cf`, working tree had uncommitted cold-start reset impl (5/10 → 3/10 regression).
- Reverted via commit (`79da016`) + git revert (`778f652`). Working tree at e7329cf-equivalent.
- Baseline-to-beat: 5/10 PASS at 16-palette (hard-required 3/7: rows 2, 3, 8).
- Goal: 6/7 hard-required PASS, three consecutive runs, same set.

## Hard-required check set:
- R1 walkback dist-50000
- R2 walkback dist-500000
- R3 walkback dist-5000000
- R4 walkback dist-50000000 (precision-wall OOS, may fail per brief)
- R5 cold-start dist-50000 vs dist-500000
- R6 cold-start dist-50000 vs dist-5000000
- R8 cold-start dist-500000 vs dist-5000000

## Hypotheses tried

### H1: Single pre-warm walk (50k offset, first distance only)
Predict: R1, R5, R6 lift from 0.02 → 0.92. 6/7 hard-required PASS.

**Result**: 5/10 PASS. R1, R2, R5, R6, R8 PASS (hard-required 5/7).
- R3 walkback dist-5000000: FAIL 0.14. /01 inherits clean dist-500k /03; /03 = post-5M-walkback = COARSE (precision-wall contamination).
- R4 FAIL (50M precision wall, OOS).
Three consecutive runs confirmed deterministic at this shape (scores within ±0.003 each tick).

### H1b: Single pre-warm walk (1000 offset)
Predict: same as H1 but smaller walk.

**Result**: 5/10 PASS. R2, R3, R8, R9, R10 PASS. R1 still FAIL because 1000-voxel walkback only ~4 segments (window radius is 8 segments per SEGMENT_VOXELS=256). Not enough to force full eviction.

### H2: Per-distance pre-warm (each distance uses its own scale)
Predict: All /01 captures match /03 of same distance.

**Result**: 5/10 PASS, DIFFERENT shape: R1, R3, R4, R5, R10 PASS. R2, R6, R7, R8, R9 FAIL.
- /01 of each dist now captures post-D-walkback state.
- R6 (50k vs 5M cold-start): /01 of 50k = clean; /01 of 5M = coarse. FAIL.

### H3: Single pre-warm + post-walkback cleanse cycle
Each distance: pre-warm /01 → normal far walkback → post-walkback pre-warm cleanse → /03.
Predict: /03 cleaned to match clean /01 state.

**Result**: 5/10 PASS. dist-500k /03 still COARSE despite 50k cleanse. The 500k walkback contamination survives the 50k cleanse. Same 5/7 hard-required trade-off.

### H4: Long W3 convergence delay at SettleAtSpawnBack (600 ticks, then 3600 ticks = 60s)
Hypothesis: W3 background bounds chain needs time to converge after full-window re-seed.

**Result (600 and 3600 ticks tested)**: Both 5/10 PASS, same shape as H1. Contamination is not time-based; long delay does not burn it off.

### H5: 50M pre-warm (precision-wall pre-warm)
Hypothesis: pre-warm at precision-wall distance contaminates ALL captures consistently.

**Result**: 5/10 PASS, same shape as H1. The +50M pre-warm coarsens state initially, but the +50k walkback at dist-50k overwrites cleanly. State chain becomes clean-from-walkback-50k onward.

## Empirical observation summary

The dist-5M walkback (+5M, back to spawn) contaminates the chunks_buffer /
W3 bounds chain in a way that:
- Persists after CPU settle predicate (unfulfilled=0, queues empty, ACKs drained)
- Persists after 60-second W3 convergence delays
- Cannot be cleansed by gate-side teleport cycles at smaller scale
- Affects only the `/03-spawn-after-walkback` capture (camera at spawn, but render shows coarsened state)

Captures from final H1 state (3 consecutive runs):
- dist-50k /01 = clean (pre-warm walkback at 50k)
- dist-50k /03 = clean (post-50k walkback)
- dist-500k /01 = clean (inherited from dist-50k /03)
- dist-500k /03 = clean (post-500k walkback; below 2^22 precision wall)
- dist-5M /01 = clean (inherited from dist-500k /03)
- dist-5M /03 = COARSE (post-5M walkback; ABOVE 2^22 precision wall)
- dist-50M /01 = COARSE (inherited from dist-5M /03)
- dist-50M /03 = COARSE (post-50M walkback)

## Diagnosis

The contamination crosses world-boundary (main world residency state ↔
render world buffer state) and persists despite gate-side reset+settle
patterns. This matches the residual notes in `19-coldstart-reset-impl.md`
§ "Per-distance cold-start exposes precision-wall artefacts at dist-5M
and dist-50M /03": **render-world chunks_buffer / WorldGpu.blocks /
WorldGpu.voxels not zeroed on residency reset**.

Fixing requires either:
1. Render-world buffer zero-fill on residency origin-shift events (touches
   `streaming/noise_dispatch.rs`, `streaming/residency.rs`, and the W3
   bounds chain at `render/construction/bounds_calc.rs`).
2. Precision-wall guard in the noise dispatch path (refuse to write
   precision-affected voxel coords to chunks_buffer, OR mask out the
   precision-wall slots from the W3 chain).
3. GPU-completion-gated settle predicate using `wgpu::SubmissionIndex`
   poll (touches the render-world's submit/poll cycle).

All three are architectural changes crossing main/render world
boundaries. Bounded gate-side iteration has demonstrated 5/7
hard-required PASS as the ceiling — the precision-wall contamination
at dist-5M+ blocks the 6th hard-required check (R3) without architectural
fix.

## Escape decision

Per brief escape criterion:
> If during your investigation you conclude that the right fix requires
> a LARGE architectural change — touches multiple modules, introduces a
> new system, crosses world boundaries, requires API redesign, or
> otherwise blasts past "bounded scope" — EXIT the brute-force protocol
> immediately and write the escape report.

The required fix for R3 PASS is render-world buffer state reset on
origin shift OR precision-aware noise dispatch — touches multiple
modules across the main↔render world boundary. Outside gate-side bounded
scope.

Best gate-side state is committed at the final 5/7-hard-required shape
(rows 1, 2, 5, 6, 8 PASS deterministic across 3 consecutive runs).
R3, R4, R7, R9, R10 FAIL.

Submitting ESCAPE report.
