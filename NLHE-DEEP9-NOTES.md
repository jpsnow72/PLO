# NLHE-DEEP9-NOTES — NLHE catalog extension: 9max ranges + 200bb / 9max spots

Build-only lane deliverable (branch `nlhe-deep9`, base = the shipped
catalog tip a52e89a). Nothing was compiled or solved: data was generated
with python3 and every new entry still has to pass the coordinator's VPS
gate (adapter parse + sample smoke solves) before anything is solved for
real. The original 2,249 catalog entries are untouched (verified below).

## What was built

| Piece | Location |
| --- | --- |
| 9max range config (anchors + reasoning) | `data/preflop-nlhe/ranges-config-nlhe-9max-v1.json` |
| 9max range builder (+ `--check`) | `tools/build_nlhe_ranges_9max.py` |
| 9max class table (equity passes) | `data/preflop-nlhe/class-table-9max.json` |
| Range sets (8 new, 17 total) | `data/preflop-nlhe/sets/constructed-nlhe-v1-9max-*.json` |
| Set index (merged, shared) | `data/preflop-nlhe/index.json` |
| Spot catalog builder (extended) | `tools/build_nlhe_spot_catalog.py` |
| Spot catalog (2,649 entries) | `data/library/spot-catalog-nlhe.json` |
| Priority order for the extras | `data/library/nlhe-priority-extras.json` |

## 9max constructed ranges (method `constructed-equity-nlhe-v1`)

`tools/build_nlhe_ranges_9max.py` is a sibling of the 6max builder: it
imports that module's evaluator, features, scoring, selection and Monte
Carlo machinery unchanged and re-runs the same construction with the
9max position set and the full-ring anchors in
`ranges-config-nlhe-9max-v1.json`. Same labelling rule as everywhere:
every set is CONSTRUCTED with provenance + config hash
(`fnv1a64:…` of the 9max config), totals-only anchors, no chart
transcribed.

Anchors (achieved totals are fitted, so anchored sets land on them;
`--check` recomputes them from the emitted hands):

| Set | Actions (% of all 1,326 combos) | Anchor |
| --- | --- | --- |
| utg-rfi | raise 12.0 | 12 (anchor) |
| mp-rfi | raise 16.0 | 16 (anchor) |
| btn-rfi (9max) | raise 42.0 | 42 (anchor) |
| sb-rfi (9max) | raise 38.0 (raise-or-fold) | 38 (anchor) |
| bb-vs-utg | 3-bet 5.0, call 16.0, fold 79.0 | 5 / 16 (anchor) |
| bb-vs-mp | 3-bet 7.0, call 20.0, fold 73.0 | 7 / 20 (anchor) |
| bb-vs-btn (9max) | 3-bet 12.0, call 29.0, fold 59.0 | 12 / 29 (anchor) |
| bb-vs-sb (9max) | 3-bet 14.0, call 42.0, fold 44.0 | 14 / 42 (anchor) |

Anchor reasoning (also in the config): published solver-derived 9max
RFI totals tighten monotonically with distance from the button — UTG
~11–13% (three extra players behind vs 6max), MP ~15–17% — while BTN
barely moves vs 6max (the same two blinds sit behind; 42 vs 44) and SB
raise-or-fold trims slightly (38 vs 40). BB defence collapses against
early opens (vs UTG call ~16 / 3-bet ~5 against the tightest range),
widens through MP (20 / 7), and sits just under the 6max line vs BTN
(12/29 vs 13/31) and vs SB (14/42 vs 15/44).

Two structural notes:

- The config seed and the first two Monte Carlo pass shapes match the
  6max config, so `equity_vs_random` / `equity_vs_reference` reproduce
  the shipped `class-table.json` exactly — the builder asserts this at
  generation time. The vs-opener passes (UTG, MP, BTN, SB order) are
  recorded in `class-table-9max.json`; `class-table.json` itself is
  owned by the 6max builder and is not modified (the 169 classes and
  multiplicities are identical, which is all the catalog builder reads
  from it).
- The 9max sets are MERGED into the shared `index.json` (existing
  entries keep order and content — git shows a pure 136-line addition).
  Run order matters: the 6max builder's `write_outputs` rewrites
  `index.json` from its own sets alone, so if it is ever re-run, re-run
  the 9max builder afterwards. The 6max builder's `--check` was taught
  to skip anchor checks for non-6max ids in the shared index (their
  totals are still recomputed; the 9max builder's own `--check` owns
  their anchors).

## Catalog extras (400 entries, appended after the original 2,249)

Per new pair: 40 flop textures + 10 seed-board turn/river roots
(4 primary-line turns, 2 primary-line rivers, 2 deep-dive turns,
2 deep-dive rivers, over disjoint slices of the existing 26 seeds).

| Matchup (entry `matchup`) | Depth / table | Flops | Turn | River |
| --- | --- | --- | --- | --- |
| UTG opens, BB calls | 100bb / 9max | 40 | 6 | 4 |
| MP opens, BB calls | 100bb / 9max | 40 | 6 | 4 |
| BTN opens, BB calls (9max) | 100bb / 9max | 40 | 6 | 4 |
| SB opens, BB calls (9max) | 100bb / 9max | 40 | 6 | 4 |
| BTN opens, BB calls (200bb) | 200bb / 6max | 40 | 6 | 4 |
| CO opens, BB calls (200bb) | 200bb / 6max | 40 | 6 | 4 |
| SB opens, BB calls (200bb) | 200bb / 6max | 40 | 6 | 4 |
| BTN opens, BB 3-bets, BTN calls (200bb) | 200bb / 6max | 40 | 6 | 4 |
| **Total extras** | | **320** | **48** | **32** |

Catalog totals: 2,649 entries (flop 2,205 / turn 230 / river 214).

- **Textures**: the same 40 canonical flops for every new matchup,
  chosen by `spread_textures()` — round-robin over the texture families
  of the 1,755 suit-isomorphism classes (families sorted, boards in
  canonical order inside each family). The 40 cover all 21 realisable
  families (monotone paired / monotone trips / two-tone trips cannot
  exist: a pair or trips always spans ≥2 / 3 suits). Using one texture
  set across matchups keeps cross-matchup comparisons clean.
- **Fields**: extras have the identical field shape as existing entries,
  plus `stack_bb` (100 or 200) and `table_max` (6 or 9). The original
  entries were NOT modified to add them — absence means 100bb / 6max.
  9max entries also carry `table_size: "9max"` (an existing field) and a
  ` (9max)` / ` (200bb)` name suffix; ids use a `9max-` prefix or a
  `-200bb` slug segment so nothing collides.
- **Matchup labels**: the 9max BTN/SB and all 200bb matchups carry a
  `(9max)` / `(200bb)` suffix in the `matchup` string so every matchup
  string in the catalog stays unique (the verifier keys pairs by it).

### Geometry derivations (0.1bb chip units)

| Matchup | Pot | Stack | Derivation |
| --- | --- | --- | --- |
| 9max SRP (UTG/MP/BTN open) | 55 | 972 | The 100bb SRP convention verbatim; early opens use the same 2.5bb sizing |
| 9max SB vs BB SRP | 60 | 972 | SB open 3bb, as the 6max pair |
| 200bb SRP (BTN/CO open) | 55 | 1972 | Same pot as 100bb; effective stack 1972 per the depth rule |
| 200bb SB vs BB SRP | 60 | 1972 | Same pot as 100bb (60); stack 1972 |
| 200bb BTN vs BB 3-bet | 220 | 1890 | Open/3-bet sizes are bb-denominated and do not scale with depth: open 25, 3-bet to 110, call → pot 220 (as 100bb); behind = 2000 − 110 = 1890 (the 100bb pair's 890 = 1000 − 110 by the same arithmetic) |

Turn/river roots reuse `root_state` unchanged (primary line: flop 33%
bet/call comes off the deeper stack; deep-dive rivers add the 50% turn
bet/call).

*Judgement call:* the 200bb entries reuse the 6max 100bb-constructed
range sets. Preflop open / 3-bet / defence decisions at these sizes are
close to depth-insensitive between 100bb and 200bb, and the sets are
construction inputs, not solver output; the entries' `stack_bb: 200`
records the depth actually solved. Building separate 200bb-anchored
sets is a config-only follow-up if the coordinator wants it.

## Priority order (`data/library/nlhe-priority-extras.json`)

All 400 extra ids in recommended solve order, generated by the catalog
builder (`build_priority`) and consistency-checked by `--verify`:

1. Turn/river roots (80), 3-bet flops (40) and 9max SRP flops (160)
   interleaved round-robin — cheapest trees first, variety throughout.
2. 200bb SRP flops vs BB (BTN + CO, 80).
3. SB-vs-BB 200bb flops (40) last — widest ranges at the deepest stack,
   the heaviest trees in the extras (the 100bb SB-vs-BB pair was already
   the catalog's measured heavyweight).

## Verification done in this lane (no cargo, per instructions)

- `tools/build_nlhe_ranges_9max.py` — generation ran its evaluator
  self-test, asserted its vs-random / vs-reference passes reproduce the
  shipped 6max class table exactly, and `--check` passes: every 9max
  set's totals recomputed from the emitted hands land on the anchors
  above (table).
- `tools/build_nlhe_ranges.py --check` passes over the merged 17-set
  index; git confirms the 9max merge is a pure addition to `index.json`
  and `class-table.json` + all nine 6max set files are byte-unchanged.
- `tools/build_nlhe_spot_catalog.py --verify` passes: the file on disk
  is pure ASCII with no `\u` escapes, a full in-memory rebuild equals
  it exactly, every entry validates against the adapter's schema rules,
  and every entry's geometry and range strings re-derive from the set
  files. The priority file is checked against the extras (same id set,
  SB-vs-BB 200bb flops last).
- **Byte-identity of the originals**: the first 2,249 entries of the
  regenerated catalog were compared against `a52e89a`'s catalog both
  deep-equal and per-entry-serialised (key order + values): 0
  mismatches. None of the originals carries `stack_bb` / `table_max`;
  all 400 extras carry both.

## Open questions for the coordinator

1. **9max tree sizes are unmeasured.** The 9max pairs solve whole
   ranges like the 6max ones; UTG/MP pairs have narrow ranges (cheap),
   but the 9max SB-vs-BB pair is a wide-vs-wide tree at 100bb — worth a
   banner read at its first gate smoke, like the 6max pairs got.
2. **200bb range sets** (see the judgement call above): if 200bb
   preflop ranges should be anchored separately, that is a third
   config + a builder re-run; the catalog entries would change range
   strings only.
3. **API/queue registration** of the new matchup strings and the
   `stack_bb` / `table_max` fields is API work outside this lane, as
   with the original catalog.
