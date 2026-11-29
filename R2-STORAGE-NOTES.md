# Off-box solve storage — Cloudflare R2 (issue #58)

The VPS library disk fits only a handful of split flops (~2–5 GB
each); the library's growth ceiling was the API host's disk. Payload
files now off-load to Cloudflare R2 (S3-compatible object storage)
while everything the server *indexes* stays local.

## Design

Two file classes in `DATA_DIR/library/`:

- **Meta sidecars** (`<id>.meta.json`) — ALWAYS on local disk. The
  library list is built from them (issue #55), so listing never
  touches R2. Settle/ingest now also record `size_bytes` (the
  payload's size) in the sidecar, so the list can report a size for
  an entry whose payload is off-box.
- **Payloads** — solve documents (`<id>.json`) and split turn parts
  (`<id>.turn-<Card>.json.br` / `.json`). These move to R2.

Components:

- `api/storage-r2.mjs` — a minimal R2 client (PUT/GET/HEAD/DELETE)
  with AWS SigV4 signing from `node:crypto` only, over `node:https`.
  PUTs use `UNSIGNED-PAYLOAD`, so ~100 MB parts stream disk→bucket
  without being buffered or hashed. Errors are `R2Error` with a
  numeric `.status` (404 distinguishable from real failures).
- `api/storage.mjs` — the facade the server uses:
  - `storeLibraryFile(localPath, filename)` — upload, HEAD-verify
    (size must match), then delete the local copy. Returns
    `{stored:'r2'}` / `{stored:'disk'}` / `{stored:'disk', warning}`.
  - `openLibraryFile(filename)` — read-through stream: local disk
    first, R2 second, `null` when neither has it.
  - `libraryFileExists(filename)` — disk OR R2 HEAD.
- `api/server.mjs` — surgical wiring (below). With no R2 env set,
  every facade call is a disk no-op and behaviour is unchanged.

## Env vars (API host only)

| Var | Meaning |
|---|---|
| `R2_ENDPOINT` | `https://<account-id>.r2.cloudflarestorage.com` |
| `R2_BUCKET` | bucket name |
| `R2_ACCESS_KEY_ID` / `R2_SECRET_ACCESS_KEY` | R2 S3 API token pair |
| `R2_KEY_PREFIX` | optional, default `library` |

Object keys are `<prefix>/<filename>` (e.g.
`library/cb6f08e8.turn-3c.json.br`). `GET /api/health` reports
`storage_r2: true/false`.

**Do NOT set the R2 env on runner instances.** A runner's settle
would off-load its local payloads, and its uploader — which reads
the local files to send them to central — would then have nothing
to upload. R2 belongs on the central API host; runners keep the
pre-#58 flow untouched.

## Wiring (server.mjs)

- **Settle** (runJob): flop — after the split + sidecar write, the
  header and every part are stored; turn/river — the document is
  stored after its write. Sidecars always stay.
- **Ingest** (POST /api/library/ingest): the stored document is
  off-loaded the same way (this is how runner split headers arrive,
  so central's disk behaviour stays uniform).
- **Part PUT** (PUT /api/solves/:id/parts/:card): the header
  existence pre-check goes through the facade (the header may be
  R2-only); after the temp+rename local write the part is stored.
- **Serving**: GET /api/library/:id and GET
  /api/solves/:id/turn/:card resolve through `openLibraryFile`
  (disk first, then R2; brotli parts are still decompressed on the
  fly). 404 semantics unchanged.
- **Held-parts accounting**: `listStoredParts` unions the disk scan
  with R2 existence checks over the header's declared turn cards,
  so a part that lives only in R2 counts as held and interrupted
  uploads still resume correctly.
- **Queue settle check**: the "library entry exists" verification
  goes through the facade (an R2-resident entry is present).
- **listLibrary**: still meta-first from disk sidecars only — no R2
  calls. The one change: the id set is the union of document files
  and sidecars, so an entry whose payload moved off-box still lists
  (size from the sidecar's `size_bytes` when the document is not
  local; sidecars written before #58 record none and list 0 until
  their next settle/ingest).

## Failure rules

- An upload or HEAD-verify failure NEVER loses a solve: the local
  file is kept, a `[storage]` warning is logged, and serving falls
  back to disk. R2 is an off-load, not a dependency.
- A part PUT that fails its R2 off-load still returns the part as
  held (it is on disk).
- Read-through: a non-404 R2 error on read surfaces as the route's
  normal error handling; a 404 in both homes is the historical 404.

## Migration

`tools/migrate-library-to-r2.mjs` moves an existing on-disk library
(run on the API host with the API's env):

```
node tools/migrate-library-to-r2.mjs --dry-run   # report only
node tools/migrate-library-to-r2.mjs             # move
```

Per payload file: if R2 already holds the key at the same size,
the local copy is deleted ("already"); otherwise it uploads,
HEAD-verifies, then deletes ("moved"). Failures keep the local
copy and exit non-zero. Idempotent and resumable; prints a
per-file line and a summary (files moved, bytes freed).

## Honest limits

- GETs stream **through the API** (disk or R2 → API → client). No
  presigned URLs, no direct R2 exposure, no ranged reads — the
  existing routes and auth are the only surface, exactly as before.
- No R2 listing calls anywhere: the sidecars are the index. If a
  payload exists in R2 with NO local sidecar, it is invisible to
  the API (and to the migration's "already" check until its local
  file is migrated).
- Held-parts accounting with R2 configured costs one header read
  plus up to two HEADs per not-on-disk card per `listStoredParts`
  call (part PUTs and split ingests). Correctness first; at 49
  cards this is tens of requests per part arrival in the worst
  case, on an upload path that is already minutes long.
- The migration moves payloads for entries whose sidecars exist
  AND for orphan payload files alike (it scans payload files, not
  sidecars); orphans become R2 objects the API cannot see (see
  above) — check for orphans before migrating a hand-managed
  library.
- R2 eventual consistency: a HEAD immediately after PUT is
  read-after-write consistent for new objects in R2's S3 API; the
  verify step relies on that, and a verify failure is safe (local
  copy kept, migration re-runnable).

## Tests

`api/storage-r2.test.mjs` (in the api suite):

- SigV4 known-answer: the AWS documentation's worked IAM example
  (fixed credentials/timestamp → published signature), pinning the
  canonical request + key chain against an external reference.
- Facade against an injected fake transport: read-through order
  (disk hit never calls R2 GET), store-then-delete only after a
  size-verified HEAD, upload/verify failure keeps the local copy,
  unconfigured = pure disk behaviour, custom prefix.
- Server level: a sidecar-only entry lists with its recorded size;
  the on-disk doc still serves; the absent doc still 404s.
