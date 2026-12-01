# NLHE-GEN — build notes (branch `nlhe-adapter`)

`engine/crates/nlhe-gen` is a new Rust crate (one binary, `nlhe-gen`)
that generates NLHE library entries for our GTO tool by adapting the
open-source `b-inary/postflop-solver` crate. It produces solve
documents in exactly our existing format (the `plo-solve` JSON shape)
plus a library meta sidecar, so NLHE entries flow through the same
library/API/UI path as PLO entries.

**Internal-only constraint (standing, Justin 2026-12-01).** The solver
crate is AGPL-3.0-or-later. `nlhe-gen` is a batch generation tool used
only inside our own pipeline: it is never shipped, never linked from
`api/` or `ui/`, the API never invokes it, and no end user ever
triggers it. Only its output documents (solve data) enter the product.
The crate's README restates this. A future commercial custom-solve
feature would need our own engine; this crate is not that engine.

## Input: the spot JSON

One JSON object (file argument, `--input`, or stdin). Unknown fields
are ignored. Schema:

| Field | Type | Required | Meaning |
|---|---|---|---|
| `game` | string | yes | Must be `"nlhe"` (a `"plo"` spot, or a missing marker, is a hard error — the marker is what keeps the two generators' spot files from being cross-fed). The output always carries `"nlhe"`. |
| `board` | string or string[] | yes | 3, 4, or 5 cards = flop/turn/river start. Accepted forms: `"As Kd 7c"`, `"AsKd7c"`, `["As","Kd","7c"]`. Cards are rank char (`2`-`9`,`T`,`J`,`Q`,`K`,`A`) + suit char (`c`,`d`,`h`,`s`). Duplicates are a hard error. |
| `starting_pot` | number | yes | Chips in the pot at the root (must be > 0). |
| `effective_stack` | number | yes | Chips behind per player at the root (must be > 0). |
| `oop_range` | string | yes | OOP range in the crate's Pio-style range-string format: comma-separated combo/class tokens with optional `:weight` suffixes, e.g. `"66+,A8s+,AJo+,K9s+:0.5,54s"`. Must be non-empty and leave at least one combo after board removal. |
| `ip_range` | string | yes | Same, for IP. |
| `bet_sizes` | object | no | Per-street menus, keyed `flop`/`turn`/`river`; each `{ "bet": [pct,...], "raise": [pct,...], "all_in": bool }`. Percentages of the pot at decision time. Missing streets/fields fall back to the house defaults below. An explicitly empty size list is a hard error (almost certainly a typo, not a request for a check/call-only menu). |
| `target_exploitability_pct` | number | no (default 0.5) | Stop when the house Nash distance (below) is at or under this % of the starting pot. `0` disables the target (run to `max_iterations`). |
| `max_iterations` | integer | no (default 100000) | Hard cap on DCFR iterations (≥ 1). The solve always stops here at the latest. |
| `check_every` | integer | no (default 10) | Measure exploitability every N iterations. |
| `compressed` | bool | no (default `true`) | Use the crate's 16-bit (i16) strategy storage. `false` = full f32 (roughly 2× memory). Env `NLHE_GEN_COMPRESSED=0|1` overrides the spot. |
| `id`, `name`, `spot_id`, `oop_range_set`, `ip_range_set` | string | no | Library metadata copied into the meta sidecar. `id` falls back to `spot_id`, then the output file stem. |
| `add_allin_threshold`, `force_allin_threshold`, `merging_threshold` | number | no | Tree-builder knobs, defaults 1.5 / 0.15 / 0.1 (the crate's). Rarely touched. |
| `rake_rate`, `rake_cap` | number | no (default 0) | Rake is **rejected when > 0**: our library is rake-free and the document format cannot represent raked EVs. |

House default menus (mirror the PLO defaults from issue #4):

- flop: bet [33, 75], raise [100], all-in **off**
- turn: bet [50, 100], raise [100], all-in **on**
- river: bet [50, 100], raise [100], all-in **on**

Donk betting: the crate builds out-of-position lead bets on later
streets from that street's own menu automatically (verified in the
spike), so no separate donk field exists; leave the street's `bet`
list in place.

## Solving

- Manual loop over `solve_step` (never the crate's one-shot `solve()`),
  target-bound from day one per the issue #56 lesson: exploitability is
  measured every `check_every` iterations with the crate's exact
  best-response evaluators, and the loop stops at the target or
  `max_iterations`. `finalize()` is called once at the end; the stored
  figures are re-measured on the finalized average strategy.
- Progress lines reuse `plo_solve::progress::ProgressReporter`, so the
  wire format is byte-identical to PLO's:
  `PROGRESS iter=<n> expl_pct=<x> elapsed_s=<s>` on stderr, cadence via
  `PLO_PROGRESS_EVERY` (default 1000). **The target is deliberately NOT
  in the progress line** — the API's progress parser
  (`api/server.mjs`) anchors its regex at end-of-line after
  `elapsed_s=`; the target is printed once in the start line on stderr
  instead. (The brief asked for the target in progress lines; doing so
  would silently break progress parsing if the API ever tails this
  binary, so the format stays identical and the deviation is recorded
  here.)
- Exploitability definition — **house Nash distance**: the SUM of both
  players' best-response gains, as % of the starting pot. The crate's
  own `compute_exploitability` returns the MEAN of the two gains; we do
  not store it anywhere. Stop rule, progress lines, document, and
  sidecar all use the sum, so an NLHE "0.5%" means the same thing as a
  PLO "0.5%". Stored absolute EVs are normalized so the two players'
  strategy EVs sum to the starting pot (the crate's raw EVs are biased
  by −pot/2 per player; the bias cancels in gains and is added back
  for presentation, matching `json.rs`).
- Storage mode: compressed (i16) by default — the spike measured the
  fixture tree at 6.74 GB f32 vs 3.50 GB i16 estimated, 3.50 GiB peak
  RSS compressed on a 2-vCPU box. On the 8 GB VPS, f32 does not fit
  safely; keep the default there.

## Output

### Solve document

Same top-level fields and flat `nodes` array as `plo-solve`'s
`json.rs`, in the same field order, with these NLHE notes:

- The first field is `"game": "nlhe"` (PLO documents have no `game`
  field; the UI infers kind from the board today — see follow-ons).
- `exploitability` carries the same 10 fields as PLO's, measured with
  the crate's exact evaluators (no bucketing: `bucket_count: 0`,
  `bucket_profile: "exact"`, `convergence_basis:
  "best_response_exact"`, `is_exact: true`, `max_combo_error_pct: 0`).
- Each node: `decision_id`, `node_id`, `player`, `street`,
  `turn_card`, `river_card`, `history`, `pot`, `to_call`, `actions`,
  `strategy` (per-combo frequency rows), `combo_action_evs` (per-combo
  per-action EVs, 3-decimal like `json.rs`). Combos are 2-card strings,
  higher card first (`"AsKd"`). `decision_id` equals `node_id` (a
  sequential DFS pre-order index; histories are the authoritative key).
- Combos that contain a dealt board card cannot occur; their rows are
  emitted all-zero (PLO convention) rather than the crate's undefined
  default row.
- `"locked": false, "locks": []` are emitted for schema stability; the
  crate supports node locking but v1 does not expose it.

### Split format (flop starts)

A flop-start tree holds on the order of a million decision nodes; a
single JSON would be ~10+ GB and nothing in the stack could load it.
Flop starts therefore emit the issue #57 split format, identical in
shape to PLO's: the `--output` file is the header document (root
metadata + flop-street nodes + `"split": { "format": 1, "turn_cards":
[...] }`), and each turn card with at least one node gets a sibling
`<stem>.turn-<Card>.json` part (`{"turn_card", "nodes"}`). Turn/river
starts emit a single whole document. Stdout output is supported only
for turn/river starts; flop starts require `--output`. All writes go
through a mirrored writeguard: free-space wait + `WAITING_FOR_SPACE`,
atomic tmp+rename, streamed assembly so a multi-GB document never sits
in memory.

### Meta sidecar

`<output stem>.meta.json` beside the document, written on file output
only. It mirrors the API settle shape (`id`, `name`, `kind`, `street`,
`board`, `oop_range_set`, `ip_range_set`, `spot_id`,
`range_expansion: null`, `locked`, `starting_pot`, `effective_stack`,
`nash_distance_pct`, `iterations`, `finished_at`, `size_bytes`) plus
`"game": "nlhe"`, the exact `oop_range`/`ip_range` strings solved,
`oop_coverage_pct`/`ip_coverage_pct` (share of the full 1,326 combos,
weights counted), `target_exploitability_pct`, `node_count`, and
`split`/`split_parts_present` for flop starts. `size_bytes` is the
header document's size for split solves (what PLO's settle records),
the document size otherwise.

## History encoding (FROZEN)

Identical scheme to PLO (`game.rs` conventions), so the UI's tree
walker needs no NLHE-specific history logic:

- Root: `"root"`. The root's children are bare tokens with no `root/`
  prefix (`"X"`, `"B(75)"`); every deeper child is
  `parent + "/" + token`. This is exactly the UI's `childHistory`
  derivation and game.rs's composition.
- Within a street, segments joined with `/`: `X` check, `F` fold, `C`
  call, `B(<n>)` bet to n chips, `BAI(<n>)` all-in bet to n, `R(<n>)`
  raise to n, `RAI(<n>)` all-in raise to n — parentheses included,
  mirroring `history_token()` in game.rs. `<n>` is the street-level
  bet-to total in chips (always an integer here: the crate's amounts
  are `i32`; PLO's `format_chip` rule would render 2 decimals for a
  fractional amount).
- Runout roots: a turn subtree hangs off its flop line as
  `<flop history>|t:<Card>` (e.g. `X/B(75)/C|t:2d`); a river subtree
  as `<turn history>|r:<Card>` (e.g. `B(75)/C|t:As/X/X|r:Kd`).
  `<Card>` is rank+suit (`As`, `Td`, `7c`).
- The crate has a single `AllIn(amount)` action; it encodes as `BAI`
  when the player faced no bet (`to_call == 0`) and `RAI` when facing
  one — the same rule `solve-flop` applies to its all-in actions.
- Node `actions` arrays carry the display labels `Check`, `Fold`,
  `Call`, `Bet(<n>)`, `BetAllIn(<n>)`, `Raise(<n>)`,
  `RaiseAllIn(<n>)` — exactly the tokens `ui/src/lib/solveTree.ts`
  parses.

## Dependencies, pins, build flags

- `postflop-solver` pinned to git rev
  `9d1509fe5077d019825f833eed04b16d342dfda1` (v0.1.0, 2023-10-01; the
  crate is unmaintained — the pin is the supply chain).
- **Resolution pins (spike finding):** `bincode = "=2.0.0-rc.3"` and
  `bincode_derive = "=2.0.0-rc.3"` are declared in `nlhe-gen`'s
  Cargo.toml although our code never calls bincode. Without them,
  resolution selects bincode 2.0.1 + bincode_derive 2.0.0-rc.3, whose
  derive output no longer matches the library (E0277 in the solver
  crate). They unify the solver's transitive tree; do not remove.
- **Build flag (spike finding):**
  `RUSTFLAGS="--cap-lints allow"` is required — the pinned crate trips
  the current rustc `dangerous_implicit_autorefs` hard error (3 sites
  in `action_tree.rs`).
- License: this crate is `AGPL-3.0-or-later` (it links the AGPL
  solver). That is deliberate and safe only under the internal-only
  constraint above.

## Gate commands (run on the VPS, never the Muse VM)

```bash
cd engine
RUSTFLAGS="--cap-lints allow" cargo build --release -p nlhe-gen
RUSTFLAGS="--cap-lints allow" cargo test -p nlhe-gen

# Fixture solve (the spike spot; writes doc + parts + meta sidecar):
PLO_PROGRESS_EVERY=10 RAYON_NUM_THREADS=2 \
  ./target/release/nlhe-gen \
  crates/nlhe-gen/fixtures/btn-vs-bb-srp-as-kd-7c.json \
  --output /tmp/nlhe-fixture/btn-vs-bb-srp-as-kd-7c.json
```

The fixture run is a real solve, not a smoke test: on the 2-vCPU VPS
the spike measured ~11.6 s/iteration and the 0.5% (house-sum) target is
expected somewhere around iteration ~250–500, i.e. roughly 1–2 hours;
compressed peak RSS was 3.50 GiB. For a quick pipeline smoke instead,
copy the fixture and set `"target_exploitability_pct": 5.0` and
`"max_iterations": 300` — that should finish in a few minutes and
still exercise split output, parts, and the sidecar end to end.
Verification of the fixture output: the document parses, the header's
`split.turn_cards` matches the part files present, every part parses,
the sidecar's `nash_distance_pct` equals the document's
`exploitability.nash_distance_pct`, and `oop_evs` + `ip_evs` at the
root sum to 55 (the starting pot) per combo.

## Judgement calls (everything not dictated by the spike or the format)

1. **House Nash distance = sum, not the crate's mean** (see Solving).
   The spike's 0.5% target was measured on the mean; the fixture keeps
   the 0.5% figure, now on the stricter sum definition (the sum is
   roughly twice the mean for balanced ranges), so NLHE library
   entries are at least as tight as PLO's. Expect the fixture to take
   somewhat longer than the spike's mean-based extrapolation.
2. **Progress line format unchanged** (target printed once at start,
   not per line) — parser-anchoring reason above.
3. **Split format for flop starts** rather than a single document —
   size forces it; it is also the library's existing flop contract.
4. **Extraction walks the solved game tree directly** (the crate's
   `PostFlopGame` navigation), enumerating chance children in
   `possible_cards()` bit order. The crate merges isomorphic deals
   internally and un-swaps strategies/EVs on read, so per-card data is
   exact. Turn parts are written in first-encounter order.
5. **Node identity**: `decision_id == node_id ==` DFS index. PLO
   derives decision ids from its own node arena; since histories are
   the lookup key everywhere in the UI, a stable sequential id is
   sufficient.
6. **Blocked combos** (holding a board card) emit zero rows, matching
   PLO's document convention.
7. **Rake rejected** rather than silently dropped.
8. **Donk sizes**: left unset in the tree config (the crate then uses
   each street's regular menu for leads) — spike-verified behavior,
   one less schema surface.
9. **Meta extras** (`oop_range`, coverages, target, node count) are
   additive; consumers reading the PLO settle shape are unaffected.
10. **Stdout mode has no sidecar** and rejects flop starts (split
    output cannot stream to stdout coherently).

## Follow-on work (NOT in this branch, by instruction)

- **Library listing**: `api/server.mjs` `listLibrary` builds entries
  from meta sidecars but does not surface a `game` field, and
  `listItem` does not copy one. NLHE sidecars already carry
  `"game": "nlhe"`; the API should pass it through and the UI should
  badge NLHE entries. Until then an NLHE entry is indistinguishable
  from PLO in the list (its document still self-identifies via the
  `game` field, and its combos are 2-card).
- **UI document sniffing**: `isRawSolve` does not check `game`; NLHE
  docs pass it structurally. If the UI ever needs to branch on game,
  read the document's `game` field (absent = PLO).
- **Brotli for split parts**: NLHE parts are emitted uncompressed,
  like PLO's today; if the library adopts `.json.br` parts (noted as
  possible in #57), NLHE follows the same switch.
- **Windows/PC runner packaging** (v3): the hourly move-to-library
  runner for Justin's PC is separate work; this crate is the binary it
  will call.
