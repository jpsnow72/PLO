# Flop finalization memory blow-up — diagnosis (written before the fix)

Tracked as GitHub issue **#68** (filed 2026-12-11; #62 is the separate
solve-phase f32/int16 storage shrink and is NOT implemented here).

Live evidence: Colab re-test 2026-12-11 (see
`~/workspace/colab-supervisor/REPORT.md`). Spot
`6max-btn-vs-bb-as-kd-7c-flop` (As Kd 7c, 300 combos/side, both ranges
capped at 300, 80-iteration budget, target 0.3%), 51 GB High-RAM VM.
Iterations run fine; the process is OOM-killed (exit -9) three times in
a row during post-iteration finalization, each time after resuming
correctly from the iter-80 checkpoint. No flop result is produced.

## Spot dimensions (measured / derived)

Measured locally with a temporary dims diagnostic on a 40-combo
truncation of the exact spot (tree shape is combo-count independent;
table entries scale ~linearly in combos/side):

- Flop-street decision nodes: 14. Live turn subtrees: **637** (one per
  closed flop history × turn card — not 49; 49 is only the count of
  distinct turn cards / checkpoint groups is 1 + 637).
- Subtree decision nodes: 1,167,474 at ~35 combos/side.
- Solver buffer entries (Σ over all decision nodes of
  combos × actions, flop street at bucket level = combo level here):
  92.7M at ~35 combos/side.
- The live checkpoint file is 14,667,716,141 bytes. A checkpoint holds
  exactly 3 f64 arrays (regrets + cumulative strategy + current
  strategy) per buffer entry, so the live spot has
  14.67e9 / 24 ≈ **611M buffer entries** and the solver tables alone
  are **14.67 GB**.
- Result-JSON scale: the formatter prints, per decision node per
  combo, the strategy frequencies AND the per-action EVs — 2 × 611M
  ≈ **1.22 billion numbers** at ~10–12 bytes each, plus ~153M
  per-combo key lines (~22 B each). Estimated output ≈ **16–19 GB**,
  inside writeguard.rs's own documented "9–27 GB for a flop".

## Residency timeline of the OLD code (51 GB VM)

- Solve phase (measured): RSS ≈ 20.9 GB = solver tables 14.67 GB +
  shared turn kernels + game (~1 GB) + traversal scratch.
- `solve_flop_impl` finalization, all while the full solver state
  (buffers + 637 subtree states + fold kernels ≈ the whole 20.9 GB)
  is still alive:
  1. `flop_average_strategies` materializes the average-strategy
     tables: +611M f64 ≈ **+4.89 GB** → ~25.8 GB.
  2. `compute_exploitability_flop` (checker): expanded flop profile
     (flop street only, negligible), per-subtree ranks
     (637 × ~0.2 MB ≈ 0.13 GB), traversal scratch → ~26.3 GB.
  3. `compute_action_evs_flop`: a second full-size record set —
     per-action EVs 611M f64 ≈ 4.89 GB + per-node EVs
     Σ combos ≈ 153M f64 ≈ 1.22 GB → in-solve peak ≈ **32 GB**.
- The bin then formats: `FlopSolveResult` still holds strategies
  (4.89 GB) + action EVs (6.11 GB) ≈ 11 GB, the game ~1 GB, and
  `format_flop_solve_result_json` builds the entire ~17 GB output as
  ONE `String` starting from `with_capacity(16384)`. Repeated
  realloc-doubling means the final growth step holds old + new
  buffers ≈ 1.5–2× the final size (≈ 25–34 GB) for the string alone.
  Total transient ≈ 11 + 1 + ~30 ≈ **42–49+ GB** — the observed
  balloon to 49.3 GB and the kernel OOM. (Partial `result.json.tmp-*`
  files of 290–506 MB show the writeguard write also started under
  this pinned, allocator-held peak on some attempts; the write itself
  streams nothing — the payload must fully exist in memory first,
  and writeguard's space wait needs its exact length.)

## Drivers, in order

- **D1 (dominant): whole-output `String` with realloc doubling.**
  Transient ≈ 2× a 16–19 GB output on top of everything else.
- **D2: solver state held through finalization.** Extraction +
  checker + action-EV phases stack two more full table sets
  (+4.89 GB strategies, +6.11 GB action EVs) on top of the live
  14.67 GB of regrets/cum/current tables that nothing after the
  iteration loop ever reads again.
- **D3: result held during formatting** (consequence of D1's API:
  format consumes `&FlopSolveResult` and returns a String; the bin
  must keep both alive simultaneously).
- D4 (minor, not worth changing): checker and action-EV passes each
  rebuild subtree ranks (~0.13 GB) and the flop-street expansion.

## Fix plan (no math, schema, checkpoint, or DCFR changes)

1. **Stream the flop result JSON.** Refactor
   `format_flop_solve_result_json` around a chunk sink: the exact
   same `push_*` builders emit header, then one chunk per node,
   then footer. The `String` API concatenates the chunks (byte-
   identical by construction); a new writer API streams them through
   a buffered writer. Formatter memory drops from ~2× output size
   to one node's chunk (~50 KB).
2. **Guarded streaming write** in writeguard.rs: same tmp-file +
   fsync + atomic rename and the same wait-for-space contract,
   applied incrementally (pre-write wait on a caller-supplied size
   estimate + reserve; free-space re-checks during the write that
   pause instead of dying with ENOSPC). Returns bytes written.
3. **Drop solver state before pricing.** In `solve_flop_impl`,
   after `flop_average_strategies` extracts the final profile, drop
   buffers, subtree states, fold kernels, kernel cache and the
   checkpoint driver before the checker and action-EV passes run.
   Nothing after the loop reads them (verified by reading the code:
   checker and action-EV consume only the extracted strategies).
   In-solve finalization peak falls from ~32 GB to
   ~20.9 − 14.67 (tables dropped; kernels/game remain ~6 GB)
   + 4.89 (strategies) + 6.11 (action EVs) ≈ **~17 GB**, and the
   post-solve residency the formatter streams against is
   game (~1 GB) + result (~11 GB) + one chunk.
   Projected total peak for the Colab spot ≈ solve-phase 20.9 GB
   (unchanged) with finalization peaking *below* the solve phase —
   comfortably inside 51 GB.
4. **Phase RSS logging** (`PHASE_RSS phase=… rss_mb=…` on stderr):
   in `solve_flop_impl` at iterations_done /
   strategies_extracted_state_dropped / checker_done /
   action_evs_done, and in `solve-flop` at game_built /
   solve_returned / write_done (with bytes). This is what the Colab
   re-test reads to prove the fix.

Explicitly NOT done: #62's f32/int16 storage shrink of the solve-
phase tables. It would cut the 14.67 GB solve-phase residency, but
finalization is a separate defect with a separate, sufficient fix;
#62 stays its own lane.
