# Issue #61 — Engine checkpointing: resumable solves (Spot-ready)

Status: built on branch `issue-61-checkpointing` (base: main `982ecb2`).
Justin unparked #61 on 2026-12-10 ("get it working so they can all
run") and explicitly approved processing the fresh clone of this
repo on the build VM (2026-12-10 23:02 EST), which is the approval
the earlier lane's execution-risk flag required.

## What was built

Engine (`engine/crates/plo-solve/src/checkpoint.rs`, new module):

- **Steppable loops, all three streets.** `solve_river`,
  `solve_turn`, and `solve_flop` each gained a
  `*_with_checkpoint(game, config, settings)` entry point; the
  historical functions delegate with checkpointing disabled and are
  byte-for-byte the old behaviour. The DCFR iteration math is
  untouched — the loops gained a resume offset (iterations continue
  from the checkpoint's count, so discount factors use the absolute
  iteration number) and a per-iteration checkpoint hook.
- **Checkpoint state** (format version 1, lossless `f64`): iteration
  count, DCFR parameters (alpha, beta, gamma), a spot/config hash,
  and per decision node — regrets, cumulative strategy, and current
  strategy. Flop checkpoints group the flop street's buffers first,
  then every turn subtree's `TurnSolverState` in subtree order.
- **Why current strategy is stored** (deviation from the issue's
  parenthetical, forced by its own acceptance test): with
  alternating updates, a node's current strategy at a checkpoint
  boundary is regret-matching applied to the regret snapshot from
  that player's *last half-iteration*, not to the regrets standing
  at the boundary — so it is not recoverable from regrets +
  cumulative strategy, and omitting it makes the resumed run
  diverge. Storing it is what makes bit-identity hold. The format
  is versioned so this can be revisited if the loop structure
  changes.
- **Spot/config hash.** Bins bind a checkpoint to
  `canonical_spot_hash`: the spot JSON canonicalized (keys sorted,
  numbers by `f64` bits) with the budget keys removed
  (`max_iterations`, `target_exploitability_pct`, `check_interval`,
  …), folded with the DCFR parameters and nodelocks. Raising the
  budget on resume — the primary use case — therefore keeps the
  checkpoint valid; any change to board, ranges, pot, stacks,
  menus, parameters, or locks invalidates it. A mismatched or
  corrupt checkpoint is a hard error, never a silent fresh start.
- **Writes** go through the #59 writeguard atomic path
  (`write_file_atomic`: temp + fsync + rename). The writeguard
  space *wait* is deliberately not applied: a checkpoint is the
  salvage path under exactly the conditions (disk pressure, a kill
  in flight) where waiting would lose the state it exists to save,
  and each write replaces the previous checkpoint of the same solve.
- **Cadence** (env, bins only): `PLO_CHECKPOINT_DIR` (or
  `PLO_CHECKPOINT_FILE`) enables checkpointing;
  `PLO_CHECKPOINT_EVERY_SECS` sets the wall-clock cadence (default
  3600); `PLO_CHECKPOINT_EVERY_ITERS` is an iteration-cadence hook
  for tests/operators. Progress lines on stderr: `CHECKPOINT`,
  `CHECKPOINT_RESUMED`, `CHECKPOINT_ERROR`.
- **SIGTERM flush.** When checkpointing is enabled, a SIGTERM
  handler (Unix `signal(2)` FFI, zero external crates — the
  writeguard pattern) sets a flag the loops poll per iteration; the
  loop writes a final checkpoint and exits 143. SIGKILL loses at
  most one cadence interval. EC2 interruption-notice polling stays
  a supervisor concern, per the issue.

Runner (`api/server.mjs`, `runJob`):

- PLO jobs spawn with `PLO_CHECKPOINT_DIR` pointing at
  `DATA_DIR/checkpoints/<spot_id|job_id>` — keyed by spot, not job
  id, so a queue item recovered under a new job id resumes the
  same checkpoint.
- Before spawning, if no local checkpoint exists, a stored
  `<key>.checkpoint` is pulled through the #58 storage facade
  (fresh-box resume). After a failed/timed-out job, the checkpoint
  is uploaded through the same facade (the local copy stays for
  same-box resume). A `done` job's checkpoint directory is removed.
- Job timeout now sends SIGTERM first and SIGKILL after
  `RUNNER_KILL_GRACE_MS` (default 30s), so a checkpointing engine
  can flush. NLHE jobs are unchanged (their adapter has its own
  pattern, #60) except for the SIGTERM-first timeout, which is a
  plain terminate for a process without a handler.

## Acceptance (gate) — results

- Bit-identity (river / turn / flop):
  `engine/crates/plo-solve/tests/checkpoint.rs` — N iterations
  uninterrupted vs checkpoint at N/2 + resume + N/2: strategies,
  combo EVs, game EVs, and checker Nash all exactly equal.
- Kill -9: the same test file spawns the real `solve-flop` binary
  on an unbounded budget, kills it with SIGKILL once a checkpoint
  lands, then re-invokes with a small budget — it resumes
  (`CHECKPOINT_RESUMED`) and finishes. A second binary test does
  the same with SIGTERM and pins the 143 exit.
- Wrong-spot checkpoint: refused with a hard error (test).
- Overhead: measured — see below.
- Full cargo suite: green — see below.
- Reference-spot Nash unchanged: the pre-existing suite (which
  pins the reference spots' Nash/EV values) passes unmodified;
  checkpointing-disabled solves are the old code path.

## Overhead measurement

Measured on the gate VM with the real `solve-flop` binary, the
checkpoint test spot (4 combos/side, exact; 2,000 iterations;
checkpoint file 3.9 MB):

- No checkpointing: **30.25s**
- Checkpoint every 100 iterations (20 checkpoints): **30.50s →
  +0.8%**
- Checkpoint every iteration (2,000 checkpoints, worst case):
  112.21s → ~41 ms per capture+serialize+atomic-write of the
  3.9 MB state.

At the production cadence (hourly), the cost is one capture per
hour: even scaled to a catalog flop's state (~two orders of
magnitude larger), a single-digit-seconds write per hour is
~0.2% — inside the ~2% target with an order of magnitude to
spare. The per-iteration hook itself (atomic load + `Instant`
read) is noise. The result JSON was **byte-identical** across all
three runs — checkpointing does not perturb the solve at any
cadence.

## Gate results (2026-12-11, this branch)

- `cargo test --release` (full workspace): **EXIT 0 — 25 test
  binaries, all ok, 0 failures**, including the pre-existing
  suites that pin the reference spots' Nash/EV values
  (reference-spot Nash unchanged) and the new
  `tests/checkpoint.rs` (6 tests: bit-identity × 3 streets,
  wrong-spot refusal, kill -9 + resume, SIGTERM flush + 143).
- `cargo test --release -p plo-solve --lib`: checkpoint module
  unit tests 7/7 (lossless round-trip, hash binding, corruption
  and mismatch refusal, canonical-hash budget invariance).
- API suite (`node --test api/*.test.mjs`): **41 pass, 0 fail**
  across all 10 files (the runner wiring is covered by the
  existing runner/storage suites; `node --check api/server.mjs`
  clean).

Two test-authoring notes from the gate: the binary tests'
scratch dirs must live on real disk, not the gate VM's 512 MiB
tmpfs — the #59 writeguard (correctly) waits for payload + 2 GiB
free before writing a result, and on tmpfs that wait never ends;
and a checkpointing engine's stderr must never be an undrained
pipe (a `CHECKPOINT` line per checkpoint fills 64 KiB quickly).

## Notes / follow-ups

- The Colab supervisor/notebook (periodic re-initiation of the
  24h background runtime against this checkpoint contract) is the
  separate follow-on Justin approved in principle on 2026-12-10;
  it is not part of this change.
- Checkpoint files for catalog-size flops are large (the f64 state
  of ~50 subtree states). Cadence is hourly by default, so the
  write volume is one state snapshot per hour per running solve.
