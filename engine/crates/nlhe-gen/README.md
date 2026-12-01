# nlhe-gen — INTERNAL-ONLY NLHE library generator

`nlhe-gen` is an offline batch tool that generates NLHE solve documents in
this repository's standard solve format (the same JSON shape the PLO engine
emits), by driving the open-source `postflop-solver` crate
(b-inary/postflop-solver, **AGPL-3.0-or-later**) as its solving core.

## The constraint (Justin's directive, 2026-12-01 — load-bearing)

The AGPL crate is an **internal-only batch generation tool**:

- It lives entirely on the generation side of the system. Nothing under
  `api/` or `ui/` depends on it, directly or transitively.
- The API **never** invokes it. There is no endpoint, job type, or code
  path by which a user request can cause this binary (or the crate inside
  it) to run.
- The binary is **never shipped**: it is not part of the Windows runner
  package, not deployed to any server that serves users, and not
  distributed in any form.
- What leaves this tool is only its *output* — solve JSON documents and
  meta sidecars, which are solver output data in our own format, placed
  into the library by the same offline placement flow as PLO solves.

Under this constraint the AGPL network-service and distribution
obligations never trigger: nothing containing the crate is conveyed to
anyone, and no one interacts with it over a network. **Any future idea
that puts this crate behind the API, in the UI, or in a downloadable
package needs a fresh license review first.**

## What it does

One spot JSON in → one solve document (+ meta sidecar) out:

```sh
nlhe-gen fixtures/btn-vs-bb-srp-as-kd-7c.json --output /path/to/<id>.json
```

- Manual DCFR iteration loop with a target-bound early stop (the
  exploitability checker runs every `check_every` iterations; the solve
  stops when the measured Nash distance reaches
  `target_exploitability_pct`), `PROGRESS` lines in the house format
  (issue #48), and the crate's 16-bit compressed storage mode by default.
- Flop-start spots emit the library's split format (issue #57): a header
  document carrying the flop street plus one `<id>.turn-<Card>.json` part
  per turn card. Turn/river-start spots emit a single whole document.
- All files land through the guarded writer (issue #59 pattern): space
  wait + atomic tmp-then-rename, streamed so a multi-GB document never
  sits in memory.

See `NLHE-GEN-NOTES.md` at the repository root for the input schema, the
frozen history encoding, the dependency pins, and the gate commands.
