# NLHE settle tearing + split-upload fall-through — issue #67

Lane: `nlhe-settlefix` (base: the #65 API tree, whose `api/server.mjs` /
`api/uploader.mjs` are byte-identical to main `af66b55`). Delta touches
only `api/server.mjs`, `api/nlhe-runner.test.mjs` (one assertion), the new
`api/nlhe-settlefix.test.mjs`, and this file. `api/uploader.mjs` needed no
change — the defect was in routing and settle, not in the uploader itself.

## The defects, as found in the code

### 1. Torn settle — `settleNlheJob` (api/server.mjs)

For a split flop the settle validated the part set against the header's
declared turn cards (that validation was correct and is unchanged), then:

1. `fs.copyFile` the header into the library,
2. `fs.copyFile` every part into the library,
3. wrote the entry meta,
4. deleted the job-dir originals.

A BTN-vs-BB flop's parts total ~53 GB, and the job dir and the library both
live on the runner's disk — so mid-settle the footprint doubled, and when
the disk filled the sequence died between steps 2 and 3 (live incident,
job `9d7b40d2`: 47 of 49 parts copied, meta never written). The library
held a torn entry: header + partial parts, no meta. Any interruption —
ENOSPC, kill, crash — between the first copy and the meta write produced
some version of the same tear.

### 2. Upload fall-through — `attemptItemUpload` (api/server.mjs)

Upload routing keyed on ONE signal: read `library/<job_id>.meta.json`;
`meta.split === true` → split upload (header + parts with resume),
anything else → whole-file upload. With the meta missing (defect 1), a
split NLHE item fell through to the whole-file path, which read the
job-dir `result.json` — for a pre-split NLHE job that file IS the split
header doc — POSTed it alone via `attemptUpload`, and marked the item
`uploaded`. Central filed a header-only entry recording
`split_parts_present: 0`; the 49 turn parts never left the runner.

## The fix

### Settle: move, validate-first, roll back on failure

`settleNlheJob` now MOVES the outputs with `fs.rename` instead of
copy-then-delete. Job dir and library are both under `DATA_DIR` (same
volume), so a rename is atomic and costs zero extra disk — the doubling
that caused the tear cannot happen. The part-set validation stays
strictly before any mutation. Sequence for a split flop:

1. rename each part into the library,
2. rename the header into the library,
3. write the meta (via the existing `writeFileAtomic`, so the meta
   itself can never be observed torn),
4. remove the consumed adapter sidecar.

Ordering rationale (what a crash between steps leaves behind):

- **Parts first** — an orphan part file is invisible: `listLibrary`
  filters `.turn-*.json` names out of the entry set, and no route
  serves a part except under an existing entry.
- **Header before meta** — `listLibrary` treats a meta without a
  document as a listable entry (that is the normal R2-resident state),
  so meta-first could surface a phantom entry whose document GETs
  404. A header without a meta instead lists through the historical
  solve-document fallback and serves correctly — degraded, never
  broken. The header is also the queue's done-marker
  (`libraryFileExists(<job>.json)` in `queueTick`).
- **Meta last** — it is the record the upload routing and the library
  list key on; it should only exist once everything it describes is
  in place.

If any step throws, the settle removes the library meta if one was
written and renames every already-moved file back to the job dir, then
rethrows (the caller marks the job errored, as before). Net invariant:
**a failed settle leaves no partial entry in the library and the job
dir whole**, so the same job can settle again. The whole-document
(turn/river) branch is a single rename + atomic meta write — atomic by
construction, nothing to roll back.

Consequences of the whole-doc move, handled in the same change:

- `attemptItemUpload`'s whole-file read now falls back to the filed
  library document when the job-dir `result.json` is gone (PLO whole
  docs keep both copies and still take the job-dir read first).
- `GET /api/solves/:id/result` falls back to the library document the
  same way.
- The meta construction was factored into `buildNlheEntryMeta(job,
  sidecar)`, shared by settle and the upload recovery below, so both
  build the identical record.

Considered edge: a runner never configures the R2 env (off-load is a
central-only concern; `storePayloadToR2` is a disk no-op there), so the
moved library document is on local disk when the upload reads it. If a
runner ever did off-load, the whole-doc upload read could miss a
document that lives only in R2 — recorded here, out of scope.

### Upload: the document declares the split, not just the sidecar

`attemptItemUpload` still takes the split path when the library meta
says `split: true`. Otherwise, before the whole-file path, it now asks
the solve document itself (`declaredSplitCards`: job-dir result doc,
else the library header — a doc with a `split.turn_cards` array
declares the split). When a split is declared but the meta is missing:

- **Recovery** (`recoverNlheSplitMeta`): when the library already
  holds the header and the COMPLETE declared part set, and the job
  dir still holds the adapter sidecar (settle removes it only after
  the meta lands — a present sidecar + missing meta is exactly the
  interrupted-settle state), the meta is rebuilt with
  `buildNlheEntryMeta` and the ordinary split upload runs. Recovery
  is gated to NLHE (catalog entry and sidecar must both say so).
- **Loud failure**: otherwise the item is marked `failed` with
  `Split solve is missing its library meta and could not be recovered
  (N of M turn parts in the library); refusing to upload the header
  alone.` Nothing is sent to central. The retry loop re-attempts on
  its interval, so a state that later becomes complete (e.g. the
  settle is re-run) recovers without intervention.

The guard runs BEFORE the whole-file library fallback read, so that
fallback can never serve a split header to `attemptUpload` either —
it only ever reads documents that declare no split.

### Exports

`settleNlheJob` and `attemptItemUpload` are now named exports of
`api/server.mjs` (alongside the existing test exports) so the new
tests can drive them directly against fixture state.

## PLO settle audit (defect 3)

The PLO paths were audited for both shapes; **neither is present**, so
no PLO code changed:

- **No copy-then-delete.** The PLO flop settle calls
  `splitFlopResult(resultPath, LIBRARY_DIR, job.id)` (api/flop-split.mjs),
  which STREAMS the raw result once and writes the header + brotli
  parts directly into the library — payload files are created in
  place, never copied. The only delete is the raw result file, after
  the meta write. On any error the splitter removes every file it
  created (`created` list in its catch block), so a failed PLO split
  leaves no partial entry — the same invariant the NLHE fix now
  provides via rollback. The PLO whole-doc branch likewise writes the
  document into the library directly (`fs.writeFile` of the raw
  result text). The central ingest route also writes what it receives
  in place and counts already-stored parts into its sidecar; it moves
  nothing.
- **No header-only fall-through.** A PLO flop job is marked `done`
  only after its library meta is written (any failure in the branch
  marks the job `error`, and uploads are attempted only for done
  queue items). Even if the upload were attempted with a missing
  meta, the whole-file path reads the job-dir `result.json` — for a
  PLO flop that is the raw multi-GB result, deleted at settle — so
  it fails with "Job result file is missing locally" rather than
  uploading anything. There is no header-only document in a PLO job
  dir to upload: the header exists only in the library. (And with
  this change, the new split guard would intercept such a state
  first anyway, per the ordering note above.)

## Tests

New file `api/nlhe-settlefix.test.mjs` (6 tests), driving the real
functions against fixture job/library state with a stub central that
records requests:

- settle split: outputs land in the library with the SAME inodes
  (rename proven, not copy); meta carries `split: true` and
  `split_parts_present` = declared count; job dir holds no payloads.
- settle interrupted: the header's destination is blocked by a
  directory so the move sequence fails after the parts moved —
  settle rejects, the library holds no meta and no part files for
  the job, and the job dir is whole (header, parts, sidecar).
- settle whole-doc: document moved (inode), meta without split
  fields, sidecar retained.
- upload guard: torn state (header + 1 of 2 parts in the library, no
  meta) → item `failed`, error names the refusal and the part count,
  and the stub central received ZERO requests.
- upload recovery: complete part set + missing meta + sidecar →
  meta rebuilt (split fields correct), item `uploaded`, central got
  1 ingest + both part PUTs with `x-part-encoding: brotli`.
- upload whole-doc: item uploads from the filed library document
  (no job-dir result), ingest body carries the whole doc.

One existing assertion changed: `api/nlhe-runner.test.mjs` pinned the
old whole-doc behaviour ("result.json stays in the job dir for the
whole-file upload path"); it now asserts the document was moved into
the library, per the rename treatment above.

Evidence (this VM, plain node; the two failure groups are the
pre-existing environment baseline, identical before and after):

- Before: `node --test api/*.test.mjs` → 36 tests, 31 pass, 5 fail
  (4× multiway equity — needs the `multiway-equity` engine binary,
  not built on this VM; 1× storage-r2 file-level harness race —
  async activity after test end).
- After: `node --test api/*.test.mjs` → 42 tests, 37 pass, same 5
  failures. `api/nlhe-settlefix.test.mjs` 6/6 and
  `api/nlhe-runner.test.mjs` 5/5 green.
