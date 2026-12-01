// NLHE runner + ingest support (issue #65): the catalog queue also
// dispatches NLHE entries — to the nlhe-gen batch generator, through
// the same job path as PLO — and NLHE results settle PRE-SPLIT (the
// generator already emitted header + plain .json turn parts + a meta
// sidecar; nothing passes through flop-split.mjs). Split parts are
// brotli-compressed at upload time so central stores the PLO wire
// format (.json.br) and the turn serve path works unchanged.
// listLibrary surfaces each entry's game ("nlhe" from the meta,
// defaulting to "plo").
//
// Boots the real server (QUEUE_ENABLED=1) against scratch catalogs
// built from real repo entries — a PLO primary catalog plus the
// spot-catalog-nlhe.json sibling the loader merges in — with a fake
// nlhe-gen (node script) that emits the adapter's output contract and
// records its argv, and the usual fake PLO engines. Run with the api
// suite: node --test api/*.test.mjs

import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { after, before, test } from 'node:test';
import { attemptSplitUpload } from './uploader.mjs';

const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'plo-nlhe-runner-'));
const engineDir = path.join(scratch, 'engine');
const dataDir = path.join(scratch, 'data');
fs.mkdirSync(engineDir, { recursive: true });

// --- Fake engines -----------------------------------------------------------

// A stand-in for the nlhe-gen generator: parses --input/--output,
// records its argv beside the output, emits one PROGRESS line, and
// writes the adapter's output contract for the spot it was handed —
// header + plain parts + meta sidecar for a flop start, a whole
// document + sidecar for a turn/river start.
const FAKE_NLHE_GEN = `#!/usr/bin/env node
const fs = require('node:fs');
const path = require('node:path');
const args = process.argv.slice(2);
const input = args[args.indexOf('--input') + 1];
const output = args[args.indexOf('--output') + 1];
const spot = JSON.parse(fs.readFileSync(input, 'utf8'));
fs.writeFileSync(path.join(path.dirname(output), 'argv.json'), JSON.stringify(args));
process.stderr.write('PROGRESS iter=10 expl_pct=1.0000 elapsed_s=0\\n');
const cards = spot.board.split(/\\s+/).filter(Boolean);
const stem = output.replace(/\\.json$/, '');
const kind = cards.length === 3 ? 'flop' : cards.length === 4 ? 'turn' : 'river';
const base = {
  game: 'nlhe',
  board: spot.board,
  starting_pot: spot.starting_pot,
  effective_stack: spot.effective_stack,
  iterations: 321,
  locked: false,
  exploitability: { nash_distance_pct: 0.42 },
  nodes: [{ history: 'root', street: kind, turn_card: null, river_card: null }],
};
const meta = {
  id: spot.id,
  name: spot.name,
  kind: kind,
  street: kind,
  board: spot.board,
  oop_range_set: spot.oop_range_set || null,
  ip_range_set: spot.ip_range_set || null,
  spot_id: spot.spot_id || spot.id,
  range_expansion: null,
  locked: false,
  starting_pot: spot.starting_pot,
  effective_stack: spot.effective_stack,
  nash_distance_pct: 0.42,
  iterations: 321,
  finished_at: '2026-12-01T00:00:00.000Z',
  size_bytes: 111,
  game: 'nlhe',
  oop_range: spot.oop_range,
  ip_range: spot.ip_range,
  target_exploitability_pct: spot.target_exploitability_pct,
  node_count: 1,
};
if (kind === 'flop') {
  const candidates = ['9s', 'As', 'Qd', '9h', 'Tc', '2c'];
  const turnCards = candidates.filter((c) => !cards.includes(c)).slice(0, 2);
  fs.writeFileSync(output, JSON.stringify({ ...base, split: { format: 1, turn_cards: turnCards } }));
  for (const card of turnCards) {
    const part = { turn_card: card, nodes: [{ history: 'X', turn_card: card, marker: 'part-' + card }] };
    fs.writeFileSync(stem + '.turn-' + card + '.json', JSON.stringify(part));
  }
  meta.split = true;
  meta.split_parts_present = turnCards.length;
} else {
  fs.writeFileSync(output, JSON.stringify(base));
}
fs.writeFileSync(stem + '.meta.json', JSON.stringify(meta, null, 2));
process.exit(0);
`;

const FAKE_PLO = `#!/usr/bin/env node
const fs = require('node:fs');
fs.writeFileSync(
  process.argv[3],
  JSON.stringify({ board: 'As Kd 7c', iterations: 25, exploitability: { nash_distance_pct: 0.25 }, nodes: [] }),
);
process.exit(0);
`;

for (const [name, body] of [
  ['nlhe-gen', FAKE_NLHE_GEN],
  ['solve-flop', FAKE_PLO],
  ['solve-turn', FAKE_PLO],
  ['solve-river', FAKE_PLO],
]) {
  const p = path.join(engineDir, name);
  fs.writeFileSync(p, body);
  fs.chmodSync(p, 0o755);
}

// --- Scratch catalogs: PLO primary + NLHE sibling ---------------------------

const repoPloCatalog = JSON.parse(
  fs.readFileSync(new URL('../data/library/spot-catalog.json', import.meta.url), 'utf8'),
);
const ploFlop = JSON.parse(
  JSON.stringify(repoPloCatalog.entries.find((e) => e.id === '6max-btn-vs-bb-as-kd-7c-flop')),
);
assert.ok(ploFlop, 'repo PLO catalog must contain the As Kd 7c flop entry');

const repoNlheCatalog = JSON.parse(
  fs.readFileSync(new URL('../data/library/spot-catalog-nlhe.json', import.meta.url), 'utf8'),
);
const nlheFlop = JSON.parse(
  JSON.stringify(
    repoNlheCatalog.entries.find((e) => e.street === 'flop' && e.game === 'nlhe'),
  ),
);
const nlheTurn = JSON.parse(
  JSON.stringify(
    repoNlheCatalog.entries.find((e) => e.street === 'turn' && e.game === 'nlhe'),
  ),
);
assert.ok(nlheFlop && nlheTurn, 'repo NLHE catalog must contain flop and turn entries');
assert.equal(nlheFlop.target_exploitability_pct, 0.5);

const catalogPath = path.join(scratch, 'catalog.json');
fs.writeFileSync(
  catalogPath,
  JSON.stringify({ schema_version: 1, name: 'primary test catalog', entries: [ploFlop] }),
);
// The sibling name is the loader's convention — this file's presence
// next to CATALOG_PATH is what merges NLHE entries into the catalog.
fs.writeFileSync(
  path.join(scratch, 'spot-catalog-nlhe.json'),
  JSON.stringify({
    schema_version: 1,
    name: 'NLHE library spot catalog',
    game: 'nlhe',
    entries: [nlheFlop, nlheTurn],
  }),
);

process.env.DATA_DIR = dataDir;
process.env.ENGINE_BIN = engineDir;
process.env.CATALOG_PATH = catalogPath;
process.env.QUEUE_ENABLED = '1';
// Distinctive value: the dispatch tests pin that NLHE jobs are killed
// at exactly this env lever, never at a smaller hard-coded cap.
process.env.JOB_TIMEOUT_MS = '3600000';

let server;
let baseUrl = '';
let engineCommandFor;
let translateNlheCatalogEntry;
let HttpError;

before(async () => {
  ({ server, engineCommandFor, translateNlheCatalogEntry, HttpError } = await import(
    './server.mjs'
  ));
  await new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      baseUrl = `http://127.0.0.1:${server.address().port}`;
      resolve();
    });
  });
});

after(async () => {
  await new Promise((resolve) => {
    server.close(() => resolve());
  });
});

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function getQueueItems() {
  const res = await fetch(`${baseUrl}/api/queue`);
  assert.equal(res.status, 200);
  return (await res.json()).items;
}

/** Polls the queue (driving ticks via control POSTs) until all items settle. */
async function watchQueue(count, timeoutMs = 60000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const tick = await fetch(`${baseUrl}/api/queue/control`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ action: 'set_concurrency', value: 1 }),
    });
    assert.equal(tick.status, 200);
    const items = await getQueueItems();
    if (
      items.length === count &&
      items.every((i) => i.state === 'done' || i.state === 'failed')
    ) {
      return items;
    }
    assert.ok(Date.now() < deadline, 'queue items did not settle in time');
    await sleep(200);
  }
}

// --- Dispatch command construction -------------------------------------------

test('engineCommandFor: NLHE argv is --input/--output on nlhe-gen; PLO stays positional; both time out at the env lever', () => {
  const nlhe = engineCommandFor({
    game: 'nlhe',
    kind: 'flop',
    engineBin: engineDir,
    spotPath: '/jobs/x/spot.json',
    resultPath: '/jobs/x/result.json',
  });
  assert.equal(nlhe.binaryName, 'nlhe-gen');
  assert.equal(nlhe.binary, path.join(engineDir, 'nlhe-gen'));
  assert.deepEqual(nlhe.args, ['--input', '/jobs/x/spot.json', '--output', '/jobs/x/result.json']);
  assert.equal(nlhe.timeoutMs, 3600000);

  const plo = engineCommandFor({
    game: 'plo',
    kind: 'flop',
    engineBin: engineDir,
    spotPath: '/jobs/x/spot.json',
    resultPath: '/jobs/x/result.json',
  });
  assert.equal(plo.binaryName, 'solve-flop');
  assert.deepEqual(plo.args, ['/jobs/x/spot.json', '/jobs/x/result.json']);
  assert.equal(plo.timeoutMs, 3600000);

  const ploRiver = engineCommandFor({
    game: 'plo',
    kind: 'river',
    engineBin: engineDir,
    spotPath: '/jobs/x/spot.json',
    resultPath: '/jobs/x/result.json',
  });
  assert.equal(ploRiver.binaryName, 'solve-river');

  const win = engineCommandFor({
    game: 'nlhe',
    kind: 'turn',
    engineBin: engineDir,
    spotPath: 's',
    resultPath: 'r',
    platform: 'win32',
  });
  assert.equal(win.binaryName, 'nlhe-gen.exe');
});

// --- NLHE translation ----------------------------------------------------------

test('translateNlheCatalogEntry: the entry passes through as the spot; status and target are validated', () => {
  const { spot, meta } = translateNlheCatalogEntry(nlheFlop);
  assert.equal(spot.game, 'nlhe');
  assert.equal(spot.board, nlheFlop.board);
  assert.equal(spot.oop_range, nlheFlop.oop_range);
  assert.equal(spot.ip_range, nlheFlop.ip_range);
  assert.equal(spot.starting_pot, nlheFlop.starting_pot);
  assert.equal(spot.effective_stack, nlheFlop.effective_stack);
  assert.deepEqual(spot.bet_sizes, nlheFlop.bet_sizes);
  assert.equal(spot.target_exploitability_pct, 0.5);
  assert.equal(spot.max_iterations, nlheFlop.max_iterations);
  assert.equal(meta.game, 'nlhe');
  assert.equal(meta.spot_id, nlheFlop.id);
  assert.equal(meta.oop_range_set, nlheFlop.oop_range_set);
  assert.equal(meta.ip_range_set, nlheFlop.ip_range_set);
  assert.equal(meta.range_expansion, null);

  const held = { ...nlheFlop, status: 'held', status_reason: 'not built yet' };
  assert.throws(
    () => translateNlheCatalogEntry(held),
    (err) =>
      err instanceof HttpError && err.status === 422 && /not ready/.test(err.message),
  );

  const badTarget = { ...nlheFlop, target_exploitability_pct: 7 };
  assert.throws(
    () => translateNlheCatalogEntry(badTarget),
    (err) =>
      err instanceof HttpError &&
      err.status === 422 &&
      /invalid target_exploitability_pct/.test(err.message),
  );
});

// --- Catalog load + queue validation -------------------------------------------

test('catalog: the NLHE sibling merges into the catalog view; queue rejects unknown ids', async () => {
  const res = await fetch(`${baseUrl}/api/catalog`);
  assert.equal(res.status, 200);
  const catalog = await res.json();
  assert.equal(catalog.name, 'primary test catalog');
  assert.deepEqual(
    catalog.entries.map((e) => e.id).sort(),
    [ploFlop.id, nlheFlop.id, nlheTurn.id].sort(),
  );

  const bad = await fetch(`${baseUrl}/api/queue`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ spot_ids: ['no-such-spot'] }),
  });
  assert.equal(bad.status, 400);
  assert.deepEqual((await bad.json()).unknown, ['no-such-spot']);
});

// --- Queue end-to-end: dispatch, pre-split settle, library ----------------------

test('queue: NLHE flop + turn dispatch to nlhe-gen and settle pre-split; the PLO flop is unchanged', async () => {
  const ids = [nlheFlop.id, nlheTurn.id, ploFlop.id];
  const res = await fetch(`${baseUrl}/api/queue`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ spot_ids: ids }),
  });
  assert.equal(res.status, 200);
  assert.deepEqual([...(await res.json()).added].sort(), [...ids].sort());

  const items = await watchQueue(3);
  const bySpot = new Map(items.map((i) => [i.spot_id, i]));
  for (const id of ids) assert.equal(bySpot.get(id).state, 'done', `${id} must be done`);

  const libraryDir = path.join(dataDir, 'library');
  const flopJobId = bySpot.get(nlheFlop.id).job_id;
  const turnJobId = bySpot.get(nlheTurn.id).job_id;
  const ploJobId = bySpot.get(ploFlop.id).job_id;

  // Job records: the NLHE jobs carry the game marker; the PLO job
  // record has no game key at all (byte-for-byte the historical shape).
  const flopJob = await (await fetch(`${baseUrl}/api/solves/${flopJobId}`)).json();
  assert.equal(flopJob.game, 'nlhe');
  assert.equal(flopJob.status, 'done');
  assert.equal(flopJob.nash_distance_pct, 0.42);
  assert.equal(flopJob.iterations, 321);
  const ploJob = await (await fetch(`${baseUrl}/api/solves/${ploJobId}`)).json();
  assert.equal(ploJob.status, 'done');
  assert.equal('game' in ploJob, false);

  // Dispatch: the job's spot.json is the catalog entry verbatim, and
  // the generator was invoked with --input/--output on the job paths.
  const flopJobDir = path.join(dataDir, 'jobs', flopJobId);
  const writtenSpot = JSON.parse(fs.readFileSync(path.join(flopJobDir, 'spot.json'), 'utf8'));
  assert.equal(writtenSpot.game, 'nlhe');
  assert.equal(writtenSpot.oop_range, nlheFlop.oop_range);
  assert.equal(writtenSpot.ip_range, nlheFlop.ip_range);
  const argv = JSON.parse(fs.readFileSync(path.join(flopJobDir, 'argv.json'), 'utf8'));
  assert.deepEqual(argv, [
    '--input',
    path.join(flopJobDir, 'spot.json'),
    '--output',
    path.join(flopJobDir, 'result.json'),
  ]);

  // Pre-split settle: header + PLAIN parts + the adapter sidecar as
  // meta, all keyed by the job id; transient job-dir outputs removed.
  const header = JSON.parse(fs.readFileSync(path.join(libraryDir, `${flopJobId}.json`), 'utf8'));
  assert.equal(header.game, 'nlhe');
  const turnCards = header.split.turn_cards;
  assert.equal(turnCards.length, 2);
  for (const card of turnCards) {
    assert.ok(
      fs.existsSync(path.join(libraryDir, `${flopJobId}.turn-${card}.json`)),
      `plain part for ${card} stored`,
    );
    assert.equal(
      fs.existsSync(path.join(libraryDir, `${flopJobId}.turn-${card}.json.br`)),
      false,
      'no brotli form in the local library — compression happens at upload',
    );
  }
  const flopMeta = JSON.parse(
    fs.readFileSync(path.join(libraryDir, `${flopJobId}.meta.json`), 'utf8'),
  );
  assert.equal(flopMeta.id, flopJobId);
  assert.equal(flopMeta.game, 'nlhe');
  assert.equal(flopMeta.split, true);
  assert.equal(flopMeta.split_parts_present, 2);
  assert.equal(flopMeta.spot_id, nlheFlop.id);
  assert.equal(flopMeta.oop_range, nlheFlop.oop_range);
  assert.equal(flopMeta.nash_distance_pct, 0.42);
  assert.equal(fs.existsSync(path.join(flopJobDir, 'result.json')), false);
  assert.equal(fs.existsSync(path.join(flopJobDir, 'result.meta.json')), false);

  // The locally stored plain part serves through the turn route.
  const served = await fetch(`${baseUrl}/api/solves/${flopJobId}/turn/${turnCards[0]}`);
  assert.equal(served.status, 200);
  const servedPart = await served.json();
  assert.equal(servedPart.turn_card, turnCards[0]);
  assert.equal(servedPart.nodes[0].marker, `part-${turnCards[0]}`);

  // Turn (whole doc): meta carries the game, no split fields, and
  // the document is MOVED into the library at settle (issue #67) —
  // the whole-file upload path reads the filed document, so no
  // job-dir copy remains.
  const turnMeta = JSON.parse(
    fs.readFileSync(path.join(libraryDir, `${turnJobId}.meta.json`), 'utf8'),
  );
  assert.equal(turnMeta.game, 'nlhe');
  assert.equal(turnMeta.split, undefined);
  assert.equal(
    fs.existsSync(path.join(dataDir, 'jobs', turnJobId, 'result.json')),
    false,
  );
  assert.ok(fs.existsSync(path.join(libraryDir, `${turnJobId}.json`)));

  // Library list: NLHE entries surface game "nlhe"; the PLO entry
  // defaults to "plo".
  const list = await (await fetch(`${baseUrl}/api/library`)).json();
  const byId = new Map(list.library.map((e) => [e.id, e]));
  assert.equal(byId.get(flopJobId).game, 'nlhe');
  assert.equal(byId.get(flopJobId).spot_id, nlheFlop.id);
  assert.equal(byId.get(turnJobId).game, 'nlhe');
  assert.equal(byId.get(ploJobId).game, 'plo');
});

// --- Split upload: brotli on the wire, round-trip through the serve route -------

test('split upload: NLHE plain parts upload as brotli, land as .json.br, and serve back decompressed', async () => {
  // A runner-side library holding an NLHE split entry in its local
  // (plain) form, as the generator + settle left it.
  const runnerLib = fs.mkdtempSync(path.join(os.tmpdir(), 'plo-nlhe-upload-'));
  const localId = 'nlherunner1';
  const boardCards = nlheFlop.board.split(/\s+/).filter(Boolean);
  const turnCards = ['9s', 'As', 'Qd', '9h'].filter((c) => !boardCards.includes(c)).slice(0, 2);
  const partNodes = (card) => [{ history: 'X', turn_card: card, marker: `part-${card}` }];
  const header = {
    game: 'nlhe',
    board: nlheFlop.board,
    starting_pot: nlheFlop.starting_pot,
    effective_stack: nlheFlop.effective_stack,
    iterations: 321,
    locked: false,
    exploitability: { nash_distance_pct: 0.42 },
    nodes: [],
    split: { format: 1, turn_cards: turnCards },
  };
  fs.writeFileSync(path.join(runnerLib, `${localId}.json`), JSON.stringify(header));
  for (const card of turnCards) {
    fs.writeFileSync(
      path.join(runnerLib, `${localId}.turn-${card}.json`),
      JSON.stringify({ turn_card: card, nodes: partNodes(card) }),
    );
  }
  fs.writeFileSync(
    path.join(runnerLib, `${localId}.meta.json`),
    JSON.stringify(
      { id: localId, game: 'nlhe', split: true, split_parts_present: turnCards.length },
      null,
      2,
    ),
  );

  const outcome = await attemptSplitUpload({
    config: { central_url: baseUrl, session_cookie: 'test-session' },
    spot: nlheFlop,
    libraryDir: runnerLib,
    localId,
  });
  assert.equal(outcome.ok, true, outcome.error ?? '');
  assert.deepEqual([...outcome.sent_parts].sort(), [...turnCards].sort());
  assert.deepEqual([...outcome.acknowledged_parts].sort(), [...turnCards].sort());

  // Central holds the brotli form only — the PLO wire/storage format.
  const centralLib = path.join(dataDir, 'library');
  for (const card of turnCards) {
    assert.ok(
      fs.existsSync(path.join(centralLib, `${nlheFlop.id}.turn-${card}.json.br`)),
      `central stores ${card} as .json.br`,
    );
    assert.equal(
      fs.existsSync(path.join(centralLib, `${nlheFlop.id}.turn-${card}.json`)),
      false,
    );
    // The runner's local copies stay plain.
    assert.ok(fs.existsSync(path.join(runnerLib, `${localId}.turn-${card}.json`)));
  }
  // Central's ingest recorded the game on the entry meta.
  const centralMeta = JSON.parse(
    fs.readFileSync(path.join(centralLib, `${nlheFlop.id}.meta.json`), 'utf8'),
  );
  assert.equal(centralMeta.game, 'nlhe');
  assert.equal(centralMeta.split, true);
  assert.equal(centralMeta.split_parts_present, turnCards.length);

  // And the uploaded part serves back through the decompressing route.
  const served = await fetch(`${baseUrl}/api/solves/${nlheFlop.id}/turn/${turnCards[0]}`);
  assert.equal(served.status, 200);
  const servedPart = await served.json();
  assert.equal(servedPart.turn_card, turnCards[0]);
  assert.deepEqual(servedPart.nodes, partNodes(turnCards[0]));
});
