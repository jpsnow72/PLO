# NLHE-API — build notes (branch `nlhe-api`, issue #65)

Runner + ingest support for NLHE solves in `api/`: the catalog queue
now dispatches NLHE entries to the `nlhe-gen` batch generator through
the same job path as PLO, NLHE results settle pre-split, split parts
are brotli-compressed at upload time, and the library list surfaces
each entry's game. UI untouched; PLO behaviour is unchanged except the
one specified addition (the `game` field on library list items,
defaulting to `"plo"`).

## How the pieces fit

### Catalog loading — one merged view

`loadCatalog()` still reads `CATALOG_PATH` (the same mechanism as
always) and now also merges the NLHE catalog when a readable one
exists: `NLHE_CATALOG_PATH` when set, else the conventional sibling
`spot-catalog-nlhe.json` next to `CATALOG_PATH` (which is where the
repo keeps it: `data/library/`). Sibling entries are appended,
deduplicated by id with the primary catalog winning. A missing or
malformed sibling is silently skipped — single-game deployments see
exactly the historical behaviour — and when `CATALOG_PATH` already IS
the NLHE catalog the merge is a no-op. Queue validation
(`POST /api/queue`), `findCatalogEntry`, and `GET /api/catalog` all
read the merged view, so NLHE ids are accepted everywhere PLO ids
are. The catalog route's top-level name/summary stay the primary
catalog's.

### Translation — pass-through, not expansion

A PLO entry's ranges live in preflop sets and are expanded by
`translateCatalogEntry`. An NLHE entry IS a complete adapter spot
document (exact range strings, `starting_pot` / `effective_stack`,
adapter-shaped `bet_sizes`), so `translateNlheCatalogEntry` only
validates and passes it through:

- `status` must be `"ready"` — the same 422 contract as PLO entries.
- The accuracy target is the entry's own `target_exploitability_pct`,
  validated by the shared `catalogTargetPct` rule ((0, 5], tier
  fallback when absent) and written back onto the spot explicitly.
- `max_iterations` is the entry's own; `QUEUE_SMOKE_MAX_ITERATIONS`,
  when set, caps it — the same operator smoke lever as PLO jobs.
- The returned job meta carries `game: "nlhe"`.

The whole entry object becomes the job's `spot.json` (the generator
ignores unknown fields), keeping the catalog the single source of the
solve definition. `queueTick` branches on `entry.game === "nlhe"`.

### The game marker lives on the job, from meta only

`submitJob` copies `meta.game === "nlhe"` onto the job record as
`job.game`. It is NEVER read from a submitted spot: `POST /api/solves`
does not pass a game in its meta, so a direct submission cannot route
to `nlhe-gen`. That is structural, not incidental — the generator is
an internal batch tool (AGPL; see NLHE-GEN-NOTES.md) and stays
reachable only through catalog queue dispatch on a runner instance
(`QUEUE_ENABLED=1`), never through the public solve endpoint. PLO job
records carry no `game` key and are byte-for-byte as before.

### Dispatch — one construction site

`engineCommandFor({ game, kind, engineBin, spotPath, resultPath })`
(pure, exported, unit-tested) builds the invocation:

- PLO: `solve-flop|solve-turn|solve-river` (+ `.exe` on Windows),
  positional argv `[spotPath, resultPath]` — exactly the historical
  invocation, now routed through the helper.
- NLHE: `nlhe-gen` (+ `.exe`), argv
  `["--input", spotPath, "--output", resultPath]`.
- Both: `timeoutMs = JOB_TIMEOUT_MS`. The env value is the operator's
  lever (runner configs set it to 24h+; NLHE flops run for hours) and
  no smaller cap is applied to NLHE jobs anywhere — the helper is the
  only place a timeout is chosen.

`runJob` spawns `command.args` and kills at `command.timeoutMs`; the
stderr/progress plumbing (issue #48) is shared, and the generator's
progress lines are byte-identical to PLO's, so NLHE jobs report
progress the same way.

### Settle — pre-split, keyed by the header

`settleNlheJob(job, dir, resultPath)` runs inside runJob's settle
try-block; nothing NLHE passes through `flop-split.mjs`.

Part keying: the header document's `split.turn_cards` is the sole
authority for the part set. For a flop start, the job dir must hold
exactly one `<stem>.turn-<Card>.json` per declared card (stem =
`result`); a missing or undeclared part throws and the job errors
rather than filing a broken entry. Header + parts are copied into the
library as `<jobId>.json` and `<jobId>.turn-<Card>.json` — the
existing part naming with the **identity** encoding — and off-loaded
to R2 under those names when configured. The transient job-dir
outputs (result, parts, sidecar) are then removed, as PLO flops
remove their raw result; the split upload path reads from the
library, never the job dir.

For a turn/river start (no `split` marker in the header) the whole
document is published the same way, the meta is forced non-split, and
`result.json` STAYS in the job dir — the whole-file upload path reads
it from there (PLO parity).

The entry meta is the adapter's sidecar, re-keyed: `id` is rewritten
to the job id (the sidecar's own id is the catalog spot id), `spot_id`
keeps the catalog id, `kind`/`street`/`board` are normalised from the
job record when the sidecar lacks them, and `game: "nlhe"` is forced.
Everything else the sidecar carries (exact range strings, coverages,
target, `size_bytes`, node count) passes through untouched. For split
entries `split: true` and `split_parts_present` are set from the
stored part count. The job's `nash_distance_pct` / `iterations` /
`finished_at` come from the sidecar. A missing/unreadable sidecar, or
one without `game: "nlhe"`, fails the settle loudly.

### Ingest (central side)

No route changes were needed for split NLHE: the header ingest
already stores a `split`-marked result as-is and tracks part arrivals
in the sidecar, and the parts PUT already accepts `brotli` or
`identity`. One addition: the ingest meta records
`game: "nlhe"` when the result document or the catalog spot carries
it (a conditional key — PLO ingest metas stay byte-for-byte as
before, with no `game` key).

### Upload — brotli at the wire boundary

`attemptSplitUpload` (uploader.mjs) reads the local meta as before.
When a part's stored encoding is `identity` AND the local meta says
`game: "nlhe"`, the part bytes are brotli-compressed (Node `zlib`,
quality 5 — the PLO splitter's setting) in memory and PUT with
`x-part-encoding: brotli`, so central stores `<id>.turn-<Card>.json.br`
and the existing serve route (prefer `.br`, stream + decompress)
works unchanged. Every other part — PLO `.br` parts, and PLO identity
fixture parts (no `game` in their meta) — is sent exactly as stored,
byte-for-byte as before. Local NLHE parts stay plain `.json` on disk;
the runner's own turn route serves them through the identity path.

Why compress at upload rather than at settle: the generator's
contract emits plain parts, the local library then mirrors the
generator's output 1:1 (settle stays a pure filing operation, and
local serving needs no decompression), and the only place the stored
form must match PLO's is central storage — which is exactly the
uploader's boundary.

### Library list — the game field

`listLibrary` items now carry `game`: from the meta sidecar on the
meta-first path (`meta.game === "nlhe" ? "nlhe" : "plo"`), and from
the document's own `game` field on the no-sidecar fallback path (PLO
documents carry no such field → `"plo"`). This is the follow-on
NLHE-GEN-NOTES.md asked for; the UI badge/switch is separate work.

## Decisions I had to make

1. **Sibling merge for the NLHE catalog** (vs a second queue or a
   CATALOG_PATH format change): one merged catalog view keeps queue
   validation, the catalog route, and upload entry lookup untouched
   downstream. `NLHE_CATALOG_PATH` is the explicit override; the
   sibling convention is the default because the repo already lays
   the two catalogs side by side.
2. **Game marker from job meta only** (see above): keeps the AGPL
   internal-only boundary structural. A side effect: `GET
   /api/solves/:id` shows `game` only on queue-dispatched NLHE jobs.
3. **Entry pass-through as spot.json**, including catalog bookkeeping
   fields (group, coverage, tier): the generator's schema says
   unknown fields are ignored, and keeping the entry whole makes the
   job dir a faithful record of what was queued. The adapter's
   sidecar gets the entry's `id`, which settle re-keys.
4. **`max_iterations` from the entry**, not `queueMaxIterations()`:
   PLO translation overrides it because PLO entries don't carry a
   meaningful cap (the catalog default is a formality); NLHE entries
   carry an authored cap (100000) alongside a real target, and the
   generator is target-bound, so the authored value stands. The
   smoke lever still caps it when set.
5. **Header is the sole split authority** at settle: keyed off the
   header's `split.turn_cards`, not the sidecar's split flag, and the
   whole-doc branch deletes any stray split fields from the meta.
6. **Brotli at upload, not at settle** (see above).
7. **`game` added to list items for every entry** (`"plo"` default):
   the brief's specified shape. This required updating
   `library-meta-list.test.mjs`'s exact key-set assertion (+ the
   `game` key, with `"plo"` value assertions) — the only existing
   test touched.

## Tests (api/nlhe-runner.test.mjs, new)

- `engineCommandFor`: NLHE argv/binary/timeout, PLO positional argv
  unchanged, river binary, Windows `.exe` for NLHE.
- `translateNlheCatalogEntry`: verbatim range/geometry/menu
  pass-through, validated target, entry `max_iterations` preserved,
  meta shape; 422 on a not-ready entry and on an out-of-range target.
- Catalog: sibling merge visible via `GET /api/catalog` (primary name
  kept, all three ids present, no duplicates); queue rejects an
  unknown id with the `unknown` list.
- Queue end-to-end (fake `nlhe-gen` + fake PLO engines): NLHE flop +
  turn and a PLO flop all settle `done`; NLHE job records carry
  `game`, the PLO job record has no `game` key; the NLHE job's
  `spot.json` is the entry verbatim and the recorded argv is
  `--input/--output` on the job paths; the flop files pre-split
  (header + plain parts + sidecar-as-meta re-keyed to the job id,
  transients removed); the plain part serves via the turn route; the
  turn entry files whole with `result.json` kept; the library list
  shows `game: "nlhe"` for both NLHE entries and `"plo"` for the PLO
  entry.
- Split upload round-trip: a runner-side NLHE entry (plain parts,
  `game: "nlhe"` meta) uploads via `attemptSplitUpload`; central
  stores `.json.br` parts only, the central meta records
  `game: "nlhe"` + split counts, the local parts stay plain, and the
  part serves back decompressed through the turn route.

## Open questions for the gate

1. The gate should run the full api suite (`node --test
   api/*.test.mjs`) — I wrote but did not run the tests on this VM.
   The existing suites to watch: `flop-split.test.mjs` (uploader
   resume behaviour — my uploader change is gated on
   `meta.game === "nlhe"`, which its fixtures never set, so it should
   be untouched), `library-meta-list.test.mjs` (updated for the
   `game` key), `target-override.test.mjs` /
   `progress.test.mjs` (dispatch now routes through
   `engineCommandFor`; argv and timeout are asserted identical in the
   new suite).
2. A real-generator smoke at the gate would strengthen the settle
   contract: run one catalog NLHE flop on the VPS through the queue
   with the real `nlhe-gen` (target 5.0 / max 300, as at the #60
   gate) and confirm the entry lists with `game: "nlhe"` and its
   parts serve. The fake in the new suite mirrors the sidecar shape
   from NLHE-GEN-NOTES.md; only a real run proves the sidecar's exact
   field set (notably that its `split` value and `size_bytes`
   semantics match what settle passes through).
3. R2 off-load of NLHE identity parts uses the existing facade
   (`storePayloadToR2` on the plain filename) — worth one
   configured-R2 check at the gate if cheap, since PLO parts off-load
   under `.br` names and NLHE's are the first identity payloads.
