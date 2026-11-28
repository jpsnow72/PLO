# WRITEGUARD-NOTES — issue #59: flop write-collision fix

Built on branch `flop-write-guard` from main `92b2b27` (#57). Build-only
lane; nothing in this note was executed on the build VM. The gate must run
the test list at the bottom.

## Why

A flop solve serializes one giant raw JSON (9–27 GB) and writes it in a
single shot at the very end of a multi-day run. On 2026-11-27/28 seven
finished solves were lost when their writes hit a full disk (ENOSPC
mid-write, no checkpointing, nothing salvageable): the disk was already at
100% when some finished, and twice two engines finished in the same minute
and consumed the free space with each other's writes. A second defect from
the same window: the runner's in-place `job.json` write was interrupted by
ENOSPC and left a 0-byte job record, which the flop-rescue daemon then
error-looped on.

## Write-path map (as found)

Engine (Rust workspace `engine/`, crate `plo-solve`):

| Binary | Write site (pre-fix) | Shape |
|---|---|---|
| `solve-flop` | `src/bin/solve-flop.rs`, `Some(path) => fs::write(path, out_json)?` | full JSON serialized to a `String` first |
| `solve-turn` | `src/bin/solve-turn.rs`, identical arm | same |
| `solve-river` | `src/bin/solve-river.rs`, identical arm | same |

All three serialize the complete payload in memory before writing, so the
payload length is always known pre-write. **Nothing in the engine streams
a result to disk** — the issue's streaming floors (30 GB flop / 4 GB
turn-river) therefore never apply; every binary uses the known-length rule
(payload + 2 GiB reserve).

Not changed (small, bounded outputs; out of the issue's scope):
`multiway-equity` (KB-scale equity JSON), `build-ranges` (preflop data
files), `measure-flop` (bench tool). The stdout path of all three solve
binaries is untouched.

Runner (`api/server.mjs`):

- `job.json`: written ONLY through `writeJobFile(job)` (5 call sites), one
  in-place `fs.writeFile` — the fix target.
- `queue.json`: `saveQueue()` was **already atomic** (temp file + rename,
  saves serialized through a promise chain, per the crash contract comment
  at the queue section). Verified, left untouched.
- Observed, out of scope: `spot.json` (written once in `runJob` before the
  engine spawns) is still an in-place write. A torn spot.json is far less
  exposed (written at job start, not after days of compute), but the same
  helper would fix it in one line if a follow-up wants it.

## What was built

### Engine: `engine/crates/plo-solve/src/writeguard.rs` (new)

`pub mod writeguard` in `lib.rs`; re-exports `write_result_file`,
`write_file_atomic`, `WRITE_RESERVE_BYTES`. All three solve binaries now
call, in their file-output arm only:

```rust
Some(path) => write_result_file(Path::new(&path), out_json.as_bytes())?,
```

`write_result_file(path, payload)`:

1. `required = payload.len() + RESERVE_BYTES` (2 GiB, saturating add).
2. `wait_for_space(parent_dir(path), required)`:
   - Free space via `statvfs(2)`: `f_bavail × (f_frsize or f_bsize)`.
   - If `free >= required`, or free space is **unknown** (see below),
     return immediately.
   - Else print `WAITING_FOR_SPACE free_gb=<n> need_gb=<n>` (stderr,
     GiB, integer floor) and re-check every 60 s.
   - After 6 h of waiting, print a `WAITING_FOR_SPACE gave up …` line and
     return — the write is attempted anyway (pre-#59 behaviour).
3. `write_file_atomic(path, payload)`: write to `<path>.tmp-<pid>` in the
   same directory, `sync_all()`, `rename()` over the final path. On any
   error the temp file is removed and the original error propagates (the
   binaries still exit 1 with `solve-* error: …`, unchanged contract).

No solve math, serializer, or JSON content is touched anywhere: the bytes
written are exactly the `out_json` string the binary already produced.

**Free-space route (judgment call).** The workspace has zero external
crates — `Cargo.lock` lists only the four workspace crates — so `libc` was
NOT already available, and adding the project's first crates.io dependency
for one syscall was judged the worse option (gate hosts would need network
fetch; the Windows packaging build gains a dependency for a Unix-only
feature). Instead `writeguard.rs` declares `statvfs` directly as an
`extern "C"` binding with a `#[repr(C)]` struct covering the five leading
fields glibc and musl agree on (all 64-bit on 64-bit targets), inside an
oversized zeroed buffer. It is gated to `#[cfg(all(unix,
target_pointer_width = "64"))]` — every host the engine ships to (Linux
burn boxes, gate hosts). On any other target (the Windows
`x86_64-pc-windows-gnullvm` runner package, 32-bit) free space returns
`None`, the wait is skipped, and the atomic write still applies:
behaviour there is today's plus atomicity. If the project later accepts a
`libc` dependency, swapping the binding is a ~20-line change confined to
`free_space_bytes`.

**Test hooks.** `PLO_WRITE_WAIT_POLL_SECS` (default 60) and
`PLO_WRITE_WAIT_MAX_SECS` (default 21600) exist so the gate can exercise
the wait on a small tmpfs without waiting hours. Unparseable values fall
back to the defaults. Production needs neither set.

**Residual race (honest limit).** Two engines that check free space in the
same instant can both pass (each sees the pre-write free figure). The
guard's decisive wins are the observed loss patterns: a finish landing on
an already-full disk now waits instead of dying (the rescue daemon /
runner settle path frees space in that window — that is exactly how the
Nov 26–28 saves were recovered by hand), and a finish whose write is
interrupted leaves no torn `result.json` for the daemon to misread. A full
cross-process write lock was deliberately not built (out of the issue's
design); the daemon-side guard is handled separately.

### Runner: `api/server.mjs`

New `writeFileAtomic(filePath, contents)` helper (unique sibling temp
`<path>.tmp-<pid>-<counter>`, write, rename; temp removed on failure).
`writeJobFile` now routes `job.json` through it. Same pattern the queue
already used; the counter keeps concurrent progress/final record writes
for the same job from sharing one temp name. No other server behaviour
changes; `queue.json` untouched.

### Unit tests added (engine, in `writeguard.rs`)

- atomic write round-trips byte-identically and leaves no temp file;
- atomic write replaces an existing file;
- `write_result_file` with space available is byte-identical;
- `free_space_bytes` returns `Some` on 64-bit Unix for a real directory,
  `None` for a missing path and on other platforms, never panics.

## What the gate must test

1. Full cargo suite (expect the previous 91 plus the 4 new writeguard
   tests, 0 failures) and the API suite via the glob invocation
   (`node --test api/*.test.mjs`) in a tree with all four engine binaries.
2. **Bit-identity**: solve a small river + turn spot with pre-#59 and
   post-#59 binaries; result files must be byte-identical (the guard may
   only change when/where bytes land).
3. **Two-finish collision simulation** (the issue's acceptance test):
   mount a small tmpfs (e.g. 6 GB), run two flop solves (or two guarded
   writes of ~4 GB payloads via a test harness) whose combined output
   exceeds it, with `PLO_WRITE_WAIT_POLL_SECS=2`; free space mid-wait
   (delete a filler file / let a split complete). Expect: `WAITING_FOR_SPACE`
   lines on the second finisher's stderr, NO engine exits 1 with ENOSPC
   while space later frees, both final `result.json` files complete and
   byte-identical to unguarded output, no `.tmp-*` litter.
4. **Give-up path**: same tmpfs, never free space, `PLO_WRITE_WAIT_MAX_SECS=5`:
   the write is attempted after the wait and fails/succeeds exactly as the
   unguarded binary would; a failed attempt leaves no temp file and no
   partial file at the final path.
5. **job.json atomicity**: run the API suite plus a manual kill -9 /
   disk-full pass over a runner writing job records; every `job.json` on
   disk parses as complete JSON (never 0 bytes), matching the rescue
   daemon's read expectations.
6. **Windows build still compiles**: `cargo build --release --target
   x86_64-pc-windows-gnullvm` for the three solve binaries (cfg fallback
   path — wait skipped, atomic write active).
