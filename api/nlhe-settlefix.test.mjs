// NLHE settle tearing + split-upload fall-through (issue #67).
//
// settleNlheJob used to COPY a split flop's header + parts into the
// library and delete the job-dir originals afterwards: on ENOSPC
// mid-copy the entry tore (job 9d7b40d2: 47 of 49 parts copied, no
// meta written). attemptItemUpload then routed on the missing meta,
// fell through to the whole-file upload, POSTed the header doc alone
// and marked the item uploaded — the turn parts never reached
// central. These tests pin the fixed behaviour:
//
// - settle MOVES the outputs (fs.rename — asserted by inode), in
//   parts → header → meta order, and rolls the moves back on any
//   failure, leaving no partial library entry and a whole job dir;
// - a split solve whose library meta is missing is never uploaded
//   header-only: with a complete part set in the library the meta
//   is rebuilt from the adapter sidecar and the split upload runs;
//   with an incomplete set the item fails loudly and nothing is sent;
// - whole-document NLHE items upload from the library document
//   settle moved there (no job-dir copy remains).
//
// settleNlheJob / attemptItemUpload are driven directly against
// fixture job/library state; a stub HTTP server stands in for
// central and records every request. Run with the api suite:
// node --test api/*.test.mjs

import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { after, before, test } from 'node:test';

const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'plo-nlhe-settlefix-'));
const dataDir = path.join(scratch, 'data');
const libraryDir = path.join(dataDir, 'library');
const jobsDir = path.join(dataDir, 'jobs');
fs.mkdirSync(libraryDir, { recursive: true });
fs.mkdirSync(jobsDir, { recursive: true });

// --- Scratch catalogs (the nlhe-runner.test.mjs arrangement) -----------------

const repoPloCatalog = JSON.parse(
  fs.readFileSync(new URL('../data/library/spot-catalog.json', import.meta.url), 'utf8'),
);
const ploFlop = repoPloCatalog.entries.find((e) => e.id === '6max-btn-vs-bb-as-kd-7c-flop');
assert.ok(ploFlop, 'repo PLO catalog must contain the As Kd 7c flop entry');
const repoNlheCatalog = JSON.parse(
  fs.readFileSync(new URL('../data/library/spot-catalog-nlhe.json', import.meta.url), 'utf8'),
);
const nlheFlop = repoNlheCatalog.entries.find((e) => e.street === 'flop' && e.game === 'nlhe');
const nlheTurn = repoNlheCatalog.entries.find((e) => e.street === 'turn' && e.game === 'nlhe');
assert.ok(nlheFlop && nlheTurn, 'repo NLHE catalog must contain flop and turn entries');

const catalogPath = path.join(scratch, 'catalog.json');
fs.writeFileSync(
  catalogPath,
  JSON.stringify({ schema_version: 1, name: 'primary test catalog', entries: [ploFlop] }),
);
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
process.env.ENGINE_BIN = path.join(scratch, 'engine');
process.env.CATALOG_PATH = catalogPath;

// Turn cards for the flop fixtures: two cards not on the flop board.
const boardCards = nlheFlop.board.split(/\s+/).filter(Boolean);
const turnCards = ['9s', 'As', 'Qd', '9h', 'Tc', '2c']
  .filter((c) => !boardCards.includes(c))
  .slice(0, 2);
assert.equal(turnCards.length, 2);

// --- Stub central --------------------------------------------------------------

const centralRequests = [];
const centralParts = new Map();
const central = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', () => {
    const body = Buffer.concat(chunks);
    centralRequests.push({ method: req.method, url: req.url, headers: req.headers, body });
    if (req.method === 'POST' && req.url === '/api/library/ingest') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ status: 'created' }));
      return;
    }
    const m = /^\/api\/solves\/([^/]+)\/parts\/([^/]+)$/.exec(req.url);
    if (req.method === 'PUT' && m) {
      const id = decodeURIComponent(m[1]);
      if (!centralParts.has(id)) centralParts.set(id, new Set());
      centralParts.get(id).add(decodeURIComponent(m[2]));
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ parts: [...centralParts.get(id)] }));
      return;
    }
    res.writeHead(404, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ error: 'not found' }));
  });
});

let settleNlheJob;
let attemptItemUpload;

before(async () => {
  await new Promise((resolve) => central.listen(0, '127.0.0.1', resolve));
  fs.writeFileSync(
    path.join(dataDir, 'runner-config.json'),
    JSON.stringify({
      central_url: `http://127.0.0.1:${central.address().port}`,
      session_cookie: 'test-session',
    }),
  );
  ({ settleNlheJob, attemptItemUpload } = await import('./server.mjs'));
});

after(async () => {
  await new Promise((resolve) => central.close(() => resolve()));
});

// --- Fixture builders ------------------------------------------------------------

function flopHeader() {
  return {
    game: 'nlhe',
    board: nlheFlop.board,
    starting_pot: nlheFlop.starting_pot,
    effective_stack: nlheFlop.effective_stack,
    iterations: 321,
    locked: false,
    exploitability: { nash_distance_pct: 0.42 },
    nodes: [{ history: 'root', street: 'flop', turn_card: null, river_card: null }],
    split: { format: 1, turn_cards: turnCards },
  };
}

function adapterSidecar(kind) {
  return {
    id: nlheFlop.id,
    name: nlheFlop.name,
    kind,
    street: kind,
    board: kind === 'flop' ? nlheFlop.board : nlheTurn.board,
    oop_range_set: nlheFlop.oop_range_set || null,
    ip_range_set: nlheFlop.ip_range_set || null,
    spot_id: nlheFlop.id,
    range_expansion: null,
    locked: false,
    starting_pot: nlheFlop.starting_pot,
    effective_stack: nlheFlop.effective_stack,
    nash_distance_pct: 0.42,
    iterations: 321,
    finished_at: '2026-12-01T00:00:00.000Z',
    size_bytes: 111,
    game: 'nlhe',
    oop_range: nlheFlop.oop_range,
    ip_range: nlheFlop.ip_range,
    target_exploitability_pct: nlheFlop.target_exploitability_pct,
    node_count: 1,
  };
}

function jobRecord(jobId, kind) {
  return {
    id: jobId,
    status: 'done',
    kind,
    board: kind === 'flop' ? nlheFlop.board : nlheTurn.board,
    name: `Catalog · ${nlheFlop.id}`,
    oop_range_set: nlheFlop.oop_range_set || null,
    ip_range_set: nlheFlop.ip_range_set || null,
    spot_id: nlheFlop.id,
    range_expansion: null,
    locked: false,
    game: 'nlhe',
    nash_distance_pct: 0.42,
    iterations: 321,
    finished_at: '2026-12-01T00:00:00.000Z',
    error: null,
  };
}

/** Job-dir outputs exactly as nlhe-gen leaves them for a flop start. */
function writeFlopJobDir(jobId) {
  const dir = path.join(jobsDir, jobId);
  fs.mkdirSync(dir, { recursive: true });
  const resultPath = path.join(dir, 'result.json');
  fs.writeFileSync(resultPath, JSON.stringify(flopHeader()));
  for (const card of turnCards) {
    fs.writeFileSync(
      path.join(dir, `result.turn-${card}.json`),
      JSON.stringify({ turn_card: card, nodes: [{ history: 'X', turn_card: card }] }),
    );
  }
  fs.writeFileSync(
    path.join(dir, 'result.meta.json'),
    JSON.stringify(adapterSidecar('flop'), null, 2),
  );
  fs.writeFileSync(path.join(dir, 'job.json'), JSON.stringify(jobRecord(jobId, 'flop'), null, 2));
  return { dir, resultPath };
}

function queueItem(jobId) {
  return {
    spot_id: nlheFlop.id,
    state: 'done',
    job_id: jobId,
    started_at: '2026-12-01T00:00:00.000Z',
    finished_at: '2026-12-01T00:00:01.000Z',
    error: null,
    upload_status: 'pending',
    upload_error: null,
  };
}

// --- Settle: move semantics -------------------------------------------------------

test('settleNlheJob: split flop outputs are MOVED into the library (rename, not copy)', async () => {
  const jobId = 'settleok1';
  const { dir, resultPath } = writeFlopJobDir(jobId);
  const headerIno = fs.statSync(resultPath).ino;
  const partIno = fs.statSync(path.join(dir, `result.turn-${turnCards[0]}.json`)).ino;
  const job = jobRecord(jobId, 'flop');
  job.status = 'running';

  await settleNlheJob(job, dir, resultPath);

  // Same inodes in the library: the files were renamed, not copied.
  assert.equal(fs.statSync(path.join(libraryDir, `${jobId}.json`)).ino, headerIno);
  assert.equal(
    fs.statSync(path.join(libraryDir, `${jobId}.turn-${turnCards[0]}.json`)).ino,
    partIno,
  );
  for (const card of turnCards) {
    assert.ok(fs.existsSync(path.join(libraryDir, `${jobId}.turn-${card}.json`)));
  }
  const meta = JSON.parse(fs.readFileSync(path.join(libraryDir, `${jobId}.meta.json`), 'utf8'));
  assert.equal(meta.id, jobId);
  assert.equal(meta.game, 'nlhe');
  assert.equal(meta.split, true);
  assert.equal(meta.split_parts_present, turnCards.length);
  assert.equal(meta.spot_id, nlheFlop.id);
  assert.equal(meta.nash_distance_pct, 0.42);

  // The job dir holds no payload outputs any more.
  assert.equal(fs.existsSync(resultPath), false);
  assert.equal(fs.existsSync(path.join(dir, 'result.meta.json')), false);
  for (const card of turnCards) {
    assert.equal(fs.existsSync(path.join(dir, `result.turn-${card}.json`)), false);
  }
  assert.equal(job.status, 'done');
  assert.equal(job.nash_distance_pct, 0.42);
  assert.equal(job.iterations, 321);
});

test('settleNlheJob: a failure mid-move rolls back — no partial entry, job dir whole', async () => {
  const jobId = 'settlebad';
  const { dir, resultPath } = writeFlopJobDir(jobId);
  // Block the header's destination with a directory: the parts move
  // first and succeed, the header rename then throws — the settle
  // must undo the part moves and write no meta.
  const headerDest = path.join(libraryDir, `${jobId}.json`);
  fs.mkdirSync(headerDest);
  const job = jobRecord(jobId, 'flop');
  job.status = 'running';

  await assert.rejects(settleNlheJob(job, dir, resultPath));

  // Job dir whole: header, both parts and the sidecar intact.
  const header = JSON.parse(fs.readFileSync(resultPath, 'utf8'));
  assert.deepEqual(header.split.turn_cards, turnCards);
  for (const card of turnCards) {
    assert.ok(fs.existsSync(path.join(dir, `result.turn-${card}.json`)), `part ${card} restored`);
  }
  assert.ok(fs.existsSync(path.join(dir, 'result.meta.json')), 'sidecar kept');

  // Library: no meta, no part files for this job (the blocking
  // directory is the test's own artifact — remove it, then nothing
  // of the entry remains).
  assert.equal(fs.existsSync(path.join(libraryDir, `${jobId}.meta.json`)), false);
  assert.deepEqual(
    fs.readdirSync(libraryDir).filter((f) => f.startsWith(`${jobId}.turn-`)),
    [],
  );
  fs.rmdirSync(headerDest);
  assert.deepEqual(fs.readdirSync(libraryDir).filter((f) => f.startsWith(jobId)), []);
});

test('settleNlheJob: a whole document is moved into the library', async () => {
  const jobId = 'settleturn';
  const dir = path.join(jobsDir, jobId);
  fs.mkdirSync(dir, { recursive: true });
  const resultPath = path.join(dir, 'result.json');
  const doc = {
    game: 'nlhe',
    board: nlheTurn.board,
    starting_pot: nlheTurn.starting_pot,
    effective_stack: nlheTurn.effective_stack,
    iterations: 321,
    locked: false,
    exploitability: { nash_distance_pct: 0.42 },
    nodes: [{ history: 'root', street: 'turn', turn_card: null, river_card: null }],
  };
  fs.writeFileSync(resultPath, JSON.stringify(doc));
  fs.writeFileSync(
    path.join(dir, 'result.meta.json'),
    JSON.stringify(adapterSidecar('turn'), null, 2),
  );
  const docIno = fs.statSync(resultPath).ino;
  const job = jobRecord(jobId, 'turn');
  job.status = 'running';

  await settleNlheJob(job, dir, resultPath);

  assert.equal(fs.existsSync(resultPath), false, 'job-dir copy moved away');
  assert.equal(fs.statSync(path.join(libraryDir, `${jobId}.json`)).ino, docIno);
  const meta = JSON.parse(fs.readFileSync(path.join(libraryDir, `${jobId}.meta.json`), 'utf8'));
  assert.equal(meta.game, 'nlhe');
  assert.equal(meta.split, undefined);
  assert.equal(meta.split_parts_present, undefined);
  // The sidecar stays in the job dir on the whole-doc branch.
  assert.ok(fs.existsSync(path.join(dir, 'result.meta.json')));
});

// --- Upload: torn-state guard ------------------------------------------------------

test('attemptItemUpload: a torn split entry (meta missing, part set incomplete) fails loudly and uploads nothing', async () => {
  const jobId = 'tornjob1';
  const { dir } = writeFlopJobDir(jobId);
  // The torn library state the old copy-settle left behind: header +
  // SOME parts filed, no meta. The job dir still holds its outputs.
  fs.copyFileSync(path.join(dir, 'result.json'), path.join(libraryDir, `${jobId}.json`));
  fs.copyFileSync(
    path.join(dir, `result.turn-${turnCards[0]}.json`),
    path.join(libraryDir, `${jobId}.turn-${turnCards[0]}.json`),
  );
  const item = queueItem(jobId);
  const requestsBefore = centralRequests.length;

  await attemptItemUpload(item);

  assert.equal(item.upload_status, 'failed');
  assert.match(item.upload_error, /refusing to upload the header alone/);
  assert.match(
    item.upload_error,
    new RegExp(`1 of ${turnCards.length} turn parts`),
  );
  assert.equal(
    centralRequests.length,
    requestsBefore,
    'nothing — not even the header — was sent to central',
  );
  assert.equal(fs.existsSync(path.join(libraryDir, `${jobId}.meta.json`)), false);
});

// --- Upload: meta recovery -----------------------------------------------------------

test('attemptItemUpload: a complete split set with a missing meta is recovered and uploaded whole', async () => {
  const jobId = 'recovjob';
  const { dir } = writeFlopJobDir(jobId);
  // Library holds header + the COMPLETE part set; only the meta is
  // missing. The job dir keeps the sidecar (and its job record) but
  // no result.json — the split declaration is read from the filed
  // header.
  fs.copyFileSync(path.join(dir, 'result.json'), path.join(libraryDir, `${jobId}.json`));
  for (const card of turnCards) {
    fs.copyFileSync(
      path.join(dir, `result.turn-${card}.json`),
      path.join(libraryDir, `${jobId}.turn-${card}.json`),
    );
  }
  fs.rmSync(path.join(dir, 'result.json'));
  const item = queueItem(jobId);
  const requestsBefore = centralRequests.length;

  await attemptItemUpload(item);

  assert.equal(item.upload_status, 'uploaded', item.upload_error ?? '');
  assert.equal(item.upload_error, null);
  // The meta was rebuilt exactly as settle builds it.
  const meta = JSON.parse(fs.readFileSync(path.join(libraryDir, `${jobId}.meta.json`), 'utf8'));
  assert.equal(meta.id, jobId);
  assert.equal(meta.game, 'nlhe');
  assert.equal(meta.split, true);
  assert.equal(meta.split_parts_present, turnCards.length);
  assert.equal(meta.spot_id, nlheFlop.id);
  // Central received the header ingest plus every part, the NLHE
  // parts brotli-compressed at the wire boundary.
  const sent = centralRequests.slice(requestsBefore);
  const ingests = sent.filter((r) => r.method === 'POST' && r.url === '/api/library/ingest');
  assert.equal(ingests.length, 1);
  assert.deepEqual(
    JSON.parse(ingests[0].body.toString('utf8')).result.split.turn_cards,
    turnCards,
  );
  const puts = sent.filter((r) => r.method === 'PUT');
  assert.equal(puts.length, turnCards.length);
  for (const put of puts) {
    assert.equal(put.headers['x-part-encoding'], 'brotli');
  }
  assert.deepEqual(
    [...centralParts.get(nlheFlop.id)].sort(),
    [...turnCards].sort(),
  );
});

// --- Upload: whole document from the library ------------------------------------------

test('attemptItemUpload: a whole-document NLHE item uploads from the filed library document', async () => {
  const jobId = 'turnjob1';
  const dir = path.join(jobsDir, jobId);
  fs.mkdirSync(dir, { recursive: true });
  // Settled state after issue #67: the document lives only in the
  // library; the job dir keeps just the sidecar + job record.
  const doc = {
    game: 'nlhe',
    board: nlheTurn.board,
    starting_pot: nlheTurn.starting_pot,
    effective_stack: nlheTurn.effective_stack,
    iterations: 321,
    locked: false,
    exploitability: { nash_distance_pct: 0.42 },
    nodes: [],
  };
  fs.writeFileSync(path.join(libraryDir, `${jobId}.json`), JSON.stringify(doc));
  const meta = { ...adapterSidecar('turn'), id: jobId };
  delete meta.split;
  delete meta.split_parts_present;
  fs.writeFileSync(path.join(libraryDir, `${jobId}.meta.json`), JSON.stringify(meta, null, 2));
  fs.writeFileSync(
    path.join(dir, 'result.meta.json'),
    JSON.stringify(adapterSidecar('turn'), null, 2),
  );
  fs.writeFileSync(path.join(dir, 'job.json'), JSON.stringify(jobRecord(jobId, 'turn'), null, 2));
  const item = queueItem(jobId);
  item.spot_id = nlheTurn.id;
  const requestsBefore = centralRequests.length;

  await attemptItemUpload(item);

  assert.equal(item.upload_status, 'uploaded', item.upload_error ?? '');
  const ingests = centralRequests
    .slice(requestsBefore)
    .filter((r) => r.method === 'POST' && r.url === '/api/library/ingest');
  assert.equal(ingests.length, 1);
  const sentResult = JSON.parse(ingests[0].body.toString('utf8')).result;
  assert.equal(sentResult.board, nlheTurn.board);
  assert.equal(sentResult.split, undefined);
});
