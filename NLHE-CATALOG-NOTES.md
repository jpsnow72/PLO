# NLHE-CATALOG-NOTES — NLHE spot catalog + constructed preflop ranges

Build-only lane deliverable (branch `nlhe-catalog`). Nothing was compiled
or solved on the Muse VM: the range/catalog data was generated with
python3 (allowed for data generation), and every catalog entry still has
to pass the coordinator's VPS gate (adapter parse + sample smoke solves)
before anything is solved for real.

## What was built

| Piece | Location |
| --- | --- |
| NLHE range config (all tunables + anchors) | `data/preflop-nlhe/ranges-config-nlhe-v1.json` |
| Range builder (+ `--check`) | `tools/build_nlhe_ranges.py` |
| Class table (169 classes) | `data/preflop-nlhe/class-table.json` |
| Range sets (9) | `data/preflop-nlhe/sets/constructed-nlhe-v1-6max-*.json` |
| Set index | `data/preflop-nlhe/index.json` |
| Spot catalog builder (+ `--verify`) | `tools/build_nlhe_spot_catalog.py` |
| Spot catalog (2,249 entries) | `data/library/spot-catalog-nlhe.json` |

The NLHE data lives in a parallel `data/preflop-nlhe/` tree (not
`data/preflop/`) so no PLO tooling can trip over 2-card sets, and the PLO
`rangeset.schema.json` (4-card hand keys) is untouched.

## Adapter contract (read from spot.rs, drives everything below)

- `nlhe-gen` spots carry **inline** `oop_range` / `ip_range` strings in
  the crate's Pio-style weighted grammar; `oop_range_set` / `ip_range_set`
  are metadata only, copied into the meta sidecar. So every catalog entry
  is a complete adapter spot document (plus catalog metadata mirroring
  the PLO entry shape), with its ranges resolved from the sets at
  generation time. There is no server-side range-expansion step for NLHE.
- Range strings emitted here are explicit class tokens (`AA`, `AKs`,
  `AKo`, ...) with `:weight` suffixes below weight 1 — no `+` shorthand —
  sorted weight-desc then label, weights rounded to 4 decimals, classes
  at weight <= 0.0005 omitted.
- Pot/stack must be positive integers (chip amounts are i32 in the
  crate); bet menu percents in (0, 1000]; rake fields absent (rake-free).

## Range construction (method `constructed-equity-nlhe-v1`)

Mirrors PLO `constructed-equity-v1` (see RANGES-NOTES.md):

1. All 1,326 combos grouped into the 169 standard classes (13 pairs /
   78 suited / 78 offsuit), multiplicities 6/4/12.
2. Equities by **seeded Monte Carlo** (numpy PCG64, seed 20261201;
   25,000 trials/class vs random, 15,000 vs the reference range = top
   25% of classes by equity-vs-random, 10,000 vs each opener's
   constructed RFI range and vs each 3-bettor's 3-bet slice). Hero combos
   are sampled uniformly inside each class. The 7-card evaluator is
   vectorised numpy and is validated against a brute-force reference
   evaluator on 3,000 random hands at every generation run.
   *Decision:* the brief described the PLO method as "exact equity vs
   random"; PLO v1's shipped implementation is itself seeded Monte Carlo
   (exact enumeration is ~1e11+ showdowns per class), so this mirrors
   the implementation, not the shorthand. Standard error at these
   counts is ~0.3pp worst-case; totals are fitted to anchors, so MC
   noise only moves boundary classes.
3. Features (exact): pair component 0.5 + 0.5*(rank/14) for pairs;
   suitedness 1.0 suited / 0.25 offsuit; connectedness by rank gap
   (ace counted low where shorter); high-card 0.6*(top/14) +
   0.4*((top+second)/28) — the PLO formula.
4. Score = 0.35*eq_random + 0.25*eq_reference + 0.12*pair +
   0.10*suitedness + 0.10*connectedness + 0.08*high_card (PLO weights;
   for response sets, equity vs the opposing range takes the
   eq_reference slot).
5. Selection: rank by score, linear ramp over +/-1pp of combo mass
   around the target, deterministic residual correction — the PLO fit.
   Defense sets: 3-bet slice = top of the response ranking fitted to
   its target; call slice ranked by equity-vs-opener x realisation
   (0.92 IP / 0.84 OOP) above a 0.30 discounted-equity floor (relaxed
   only if the target is unreachable), each class capped at
   1 - its 3-bet frequency. Continuation sets (vs 3-bet) follow the PLO
   v1.1 pattern: eligible classes are BTN's opens, frequencies are
   conditional on having opened, 4-bet slice is the top band, call the
   next.

### Sets and totals vs anchors

Achieved totals are recomputed from the emitted hands by `--check`
(they are fitted, so anchored sets land on their anchors):

| Set | Actions (% of all 1,326 combos) | Anchor |
| --- | --- | --- |
| btn-rfi | raise 44.0 | 44 (anchor) |
| co-rfi | raise 27.0 | 27 (anchor) |
| sb-rfi | raise 40.0 (raise-or-fold) | 40 (anchor) |
| bb-vs-btn | 3-bet 13.0, call 31.0, fold 56.0 | 13 / 31 (anchor) |
| bb-vs-co | 3-bet 10.0, call 22.0, fold 68.0 | 10 / 22 (anchor) |
| bb-vs-sb | 3-bet 15.0, call 44.0, fold 41.0 | 15 / 44 (anchor) |
| sb-vs-btn | 3-bet 11.0, call 8.0, fold 81.0 | 11 / 8 (anchor) |
| btn-vs-bb-3bet | conditional on opening: call 38.0% of opens, 4-bet 17.0% of opens (unconditional: call 16.72, 4-bet 7.48) | no-anchor |
| btn-vs-sb-3bet | conditional on opening: call 35.0% of opens, 4-bet 16.0% of opens (unconditional: call 15.40, 4-bet 7.04) | no-anchor |

Two construction decisions worth recording:

- **Pairs take neutral 0.5 suitedness/connectedness components.** The
  first generation pass zeroed both slots for pairs (the literal PLO
  reading) and produced a BTN range that folded 22 while raising 32s:
  in PLO a pair class still carries suit/run structure from its other
  two cards, so the blend never zeroed both slots there. The midpoint
  is the honest 2-card mirror; with it, all pairs open on BTN and the
  boundary falls among the weak offsuit hands, as published ranges do.
- **Canonical flop representatives relabel suits by first occurrence**,
  so the fixture's texture appears in the 1,755 as `As Kh 7d`, not
  `As Kd 7c` (same texture, suit-isomorphic). The literal seed boards
  (including `As Kd 7c`) are used for the seed-based turn/river entries.

Anchors are totals-level standard published 6max solver-derived
frequencies (rake-free), used as cross-check anchors only — no chart was
transcribed. Continuation targets carry kind `no-anchor` (the PLO v1.1
honesty rule): internal construction parameters, never presented as
externally validated.

## Spot catalog

- Wrapper mirrors the PLO catalog (`schema_version`, `name`,
  `generated_by`, `source_data`, `summary`, `entries`).
- **BTN vs BB SRP flops: all 1,755 strategically distinct textures.**
  Enumerated by canonicalising all 22,100 flops under suit isomorphism
  (suits relabelled by first occurrence to s,h,d,c, ranks descending);
  the generator asserts the count is exactly 1,755. Each carries a
  `board_family` from a deterministic texture classifier
  (suit pattern x paired/trips x height x connected/dry).
- Other matchups (CO vs BB SRP, SB vs BB SRP, BTN vs SB SRP, BTN vs BB
  3-bet, BTN vs SB 3-bet): representative subsets over the PLO catalog's
  26 texture seeds — 26 flops each, 13 primary-line + 13 deep-dive
  turn/river roots each. BTN vs BB also gets 26 primary + 26 deep-dive
  turn/river roots over the same seeds.
- Turn/river roots use the PLO standard lines (primary: flop OOP check,
  IP bet 33%, OOP call, then check/check to the river root; deep-dive:
  flop check/check, river roots add a turn 50% bet/call), with runouts
  chosen by the PLO blank-card rule (non-adjacent ranks, so a seed's
  texture survives). Entry ids keep the PLO convention
  (`6max-btn-vs-bb-as-kd-7c-flop`, deep dives prefixed `deep-dive-`).
- Targets (house tiers): flop 0.5%, turn 0.3%, river 0.1%.
  `max_iterations` 100000, `check_every` 10, `compressed` true —
  the fixture's values.
- Coverage: NLHE ranges solve whole (no combo cap), so coverage is the
  adapter's own definition — the side's total range weight as % of the
  1,326 combos; continuation sides use the product weight
  (RFI frequency x conditional frequency).

### Geometry decisions (0.1bb units, 100bb stacks)

| Matchup | Pot | Stack | Derivation |
| --- | --- | --- | --- |
| BTN vs BB SRP | 55 | 972 | The proven fixture, verbatim (BTN open 2.5bb, BB calls) |
| CO vs BB SRP | 55 | 972 | Same 2.5bb open geometry as BTN |
| SB vs BB SRP | 60 | 972 | SB open 3bb (30 + 30); stack kept at the fixture's 972 convention |
| BTN vs SB SRP | 55 | 972 | BTN open 2.5bb, SB calls |
| BTN vs BB 3-bet | 220 | 890 | Open 25, BB 3-bet to 110, call: pot 220, behind 1000-110 |
| BTN vs SB 3-bet | 200 | 900 | Open 25, SB 3-bet to 100, call: pot 200, behind 1000-100 |

*Decision:* the fixture's 972 is not exact arithmetic (2.5bb invested
would leave 975); it is the spike-proven effective stack, so SRP roots
keep 972 verbatim rather than re-deriving per seat, and the 3-bet
geometries use exact arithmetic from the same sizing logic. Later-street
bets are rounded to whole chips (33% of 55 = 18; 50% of 55 = 28) because
the crate takes integer chips — the PLO catalog's fractional chips are
not available here.

## Verification done in this lane (no cargo, per instructions)

- `tools/build_nlhe_ranges.py` runs its evaluator self-test, generates,
  then `--check` recomputes every set's totals from the emitted hands
  and asserts: 169 classes per set, per-class frequencies sum to 1,
  anchored totals within 1pp of the config anchors, continuation totals
  within 1pp of their (no-anchor) targets as % of the opening range.
- `tools/build_nlhe_spot_catalog.py --verify` asserts the file on disk
  is pure ASCII with no `\\u` escapes, rebuilds the catalog in memory
  and requires exact equality, validates every entry against the
  adapter's schema rules (board shape, integer pot/stack, range-token
  grammar, menu shape, targets), and re-derives every entry's geometry
  and range strings from the set files.

## Open questions for the coordinator

1. **Range-token grammar at the gate:** entries use explicit class
   tokens with `:weight` suffixes (no `+` shorthand). The fixture and
   NLHE-GEN-NOTES show weights on ranged tokens (`K9s+:0.5`); bare class
   tokens (`54s`) also appear in the fixture. The smoke solves will
   confirm the crate accepts this exact emission form for all 9 sets.
2. **Catalog file size / API:** 2,249 entries with inline range strings
   is a multi-MB JSON. The PLO catalog is loaded by the API from
   `data/library/`; whether the NLHE catalog should register in the same
   loader (and whether the queue should accept `game: "nlhe"` spot ids)
   is API work outside this lane — entries are shaped so a loader can
   hand each one to `nlhe-gen` verbatim.
3. **SB open size:** SB-vs-BB geometry assumes a 3bb SB open (pot 60).
   If the house standard becomes 2.5bb (pot 55 like BTN), it is a
   one-line geometry change plus regeneration.
4. **9max / 8max NLHE:** out of scope here (core 6max matchups only,
   per the brief); the constructed-range method extends directly if
   wanted.
5. **Equity noise at boundaries:** MC standard error ~0.3pp can swap
   adjacent boundary classes between seeds. The seed is pinned in the
   config and recorded in the class table; re-rolls should be treated
   as a config change, not a refresh.

## Coordinator gate record (2026-12-01, VPS, shipped nlhe-gen binary)
- 8 contract smokes (15 iterations each, one per matchup + turn + river): ALL 8 solved their iterations — every range set parses, every tree builds, DCFR steps + final measurement run for all 6 matchups.
- Extraction/split/meta verified end-to-end: BTN-vs-BB 3-bet flop (49/49 parts), BTN-vs-SB 3-bet flop (49/49), turn, river.
- The 4 SRP flop smokes then failed at the WRITE with ENOSPC — environmental, not a defect: an SRP flop document at catalog width is ~10-19 GB of raw JSON (measured from extraction debris) and the VPS disk had ~11 GB free. The write path is the same code the 3-bet/turn/river smokes verified.
- Tree memory at catalog width (crate banner, f32 / i16-compressed): BTN vs BB 3.90/1.99 GiB · CO vs BB 8.32/4.29 · SB vs BB 13.97/7.11 · BTN vs SB 9.04/4.64. Per-iteration on 2 vCPUs: ~5s (BTN) to ~43s (SB vs BB, the heavyweight).
- Hard requirements carried into the PC runner package: >=30 GB free-space guard before each solve; extraction scratch deleted with each job (upload-verify-delete covers outputs only); brotli for NLHE parts recommended (stored size only — scratch is unchanged).
