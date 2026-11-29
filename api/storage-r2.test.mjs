// Off-box library storage (issue #58): SigV4 known-answer test,
// storage-facade behaviour against a fake R2 transport, and the
// server-level consequence — an entry whose payload is not on local
// disk still lists from its meta sidecar.
//
// Run with the api suite: node --test api/*.test.mjs
// No real R2 credentials are used anywhere in this file.

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import { after, before, test } from 'node:test';
import { createLibraryStorage } from './storage.mjs';
import {
  createR2Client,
  r2ConfigFromEnv,
  r2Configured,
  sigv4Sign,
} from './storage-r2.mjs';

// --- SigV4 known-answer test -------------------------------------------------
// The worked example from the AWS SigV4 documentation ("Examples of
// the complete Version 4 signing process", IAM ListUsers): fixed
// credentials, fixed timestamp, published expected signature. This
// pins the canonical-request construction and the HMAC key chain
// against an external reference, not against this module's own
// output.

test('SigV4 signature matches the AWS documentation worked example', () => {
  const emptyHash = createHash('sha256').update('').digest('hex');
  assert.equal(
    emptyHash,
    'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',
  );
  const signed = sigv4Sign({
    method: 'GET',
    host: 'iam.amazonaws.com',
    path: '/',
    query: 'Action=ListUsers&Version=2010-05-08',
    headers: {
      'content-type': 'application/x-www-form-urlencoded; charset=utf-8',
      host: 'iam.amazonaws.com',
      'x-amz-date': '20150830T123600Z',
    },
    payloadHash: emptyHash,
    accessKeyId: 'AKIDEXAMPLE',
    secretAccessKey: 'wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY',
    region: 'us-east-1',
    service: 'iam',
    date: '20150830T123600Z',
  });
  assert.equal(
    signed.canonicalRequest,
    [
      'GET',
      '/',
      'Action=ListUsers&Version=2010-05-08',
      'content-type:application/x-www-form-urlencoded; charset=utf-8',
      'host:iam.amazonaws.com',
      'x-amz-date:20150830T123600Z',
      '',
      'content-type;host;x-amz-date',
      'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',
    ].join('\n'),
  );
  assert.equal(
    signed.signature,
    '5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7',
  );
  assert.match(
    signed.authorization,
    /^AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE\/20150830\/us-east-1\/iam\/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d672d79/,
  );
});

test('R2 config requires all four values; prefix defaults to "library"', () => {
  assert.equal(r2Configured({}), false);
  assert.equal(createR2Client({}), null);
  const partial = {
    R2_ENDPOINT: 'https://acct.r2.cloudflarestorage.com',
    R2_BUCKET: 'plo-solves',
    R2_ACCESS_KEY_ID: 'key',
  };
  assert.equal(r2Configured(partial), false);
  const full = { ...partial, R2_SECRET_ACCESS_KEY: 'secret' };
  assert.equal(r2Configured(full), true);
  const cfg = r2ConfigFromEnv(full);
  assert.equal(cfg.prefix, 'library');
  assert.equal(cfg.endpoint, 'https://acct.r2.cloudflarestorage.com');
  assert.equal(
    r2ConfigFromEnv({ ...full, R2_KEY_PREFIX: '/solves/' }).prefix,
    'solves',
  );
  assert.notEqual(createR2Client(full), null);
});

// --- Storage facade against a fake transport ---------------------------------

function fakeTransport() {
  const objects = new Map();
  const calls = { put: 0, get: 0, head: 0, delete: 0 };
  return {
    objects,
    calls,
    async put(key, body, contentLength) {
      calls.put += 1;
      const chunks = [];
      for await (const chunk of body) chunks.push(chunk);
      const buf = Buffer.concat(chunks);
      if (typeof contentLength === 'number' && buf.length !== contentLength) {
        throw Object.assign(new Error('length mismatch'), { status: 400 });
      }
      objects.set(key, buf);
      return { status: 200 };
    },
    async get(key) {
      calls.get += 1;
      const buf = objects.get(key);
      if (!buf) throw Object.assign(new Error('not found'), { status: 404 });
      return { stream: Readable.from([buf]), size: buf.length };
    },
    async head(key) {
      calls.head += 1;
      const buf = objects.get(key);
      return buf ? { exists: true, size: buf.length } : { exists: false, size: null };
    },
    async delete(key) {
      calls.delete += 1;
      objects.delete(key);
      return { status: 204 };
    },
  };
}

async function streamText(stream) {
  const chunks = [];
  for await (const chunk of stream) chunks.push(chunk);
  return Buffer.concat(chunks).toString('utf8');
}

function scratchLibrary() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'plo-storage-'));
  const libraryDir = path.join(dir, 'library');
  fs.mkdirSync(libraryDir, { recursive: true });
  return { dir, libraryDir };
}

test('storeLibraryFile uploads, verifies by HEAD, then deletes local', async () => {
  const { dir, libraryDir } = scratchLibrary();
  try {
    const transport = fakeTransport();
    const storage = createLibraryStorage({ libraryDir, transport, env: {} });
    assert.equal(storage.configured, true);
    const local = path.join(libraryDir, 'abc123.json');
    fs.writeFileSync(local, '{"board":"As Kd 7c"}');
    const outcome = await storage.storeLibraryFile(local, 'abc123.json');
    assert.deepEqual(outcome, {
      stored: 'r2',
      size: Buffer.byteLength('{"board":"As Kd 7c"}'),
    });
    assert.equal(fs.existsSync(local), false);
    assert.equal(
      transport.objects.get('library/abc123.json').toString('utf8'),
      '{"board":"As Kd 7c"}',
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('storeLibraryFile keeps the local copy when verification fails', async () => {
  const { dir, libraryDir } = scratchLibrary();
  try {
    const transport = fakeTransport();
    const lyingHead = {
      ...transport,
      async head(key) {
        const real = await transport.head(key);
        return real.exists ? { exists: true, size: real.size + 1 } : real;
      },
    };
    const storage = createLibraryStorage({ libraryDir, transport: lyingHead, env: {} });
    const local = path.join(libraryDir, 'big.turn-3c.json.br');
    fs.writeFileSync(local, 'part-bytes');
    const outcome = await storage.storeLibraryFile(local, 'big.turn-3c.json.br');
    assert.equal(outcome.stored, 'disk');
    assert.match(outcome.warning, /verify failed/);
    assert.equal(fs.readFileSync(local, 'utf8'), 'part-bytes');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('storeLibraryFile keeps the local copy when the upload throws', async () => {
  const { dir, libraryDir } = scratchLibrary();
  try {
    const transport = fakeTransport();
    transport.put = async () => {
      throw Object.assign(new Error('R2 PUT failed with HTTP 503'), { status: 503 });
    };
    const storage = createLibraryStorage({ libraryDir, transport, env: {} });
    const local = path.join(libraryDir, 'doc.json');
    fs.writeFileSync(local, 'payload');
    const outcome = await storage.storeLibraryFile(local, 'doc.json');
    assert.equal(outcome.stored, 'disk');
    assert.match(outcome.warning, /503/);
    assert.equal(fs.existsSync(local), true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('unconfigured storage is a disk no-op', async () => {
  const { dir, libraryDir } = scratchLibrary();
  try {
    const storage = createLibraryStorage({ libraryDir, transport: null, env: {} });
    assert.equal(storage.configured, false);
    const local = path.join(libraryDir, 'doc.json');
    fs.writeFileSync(local, 'payload');
    assert.deepEqual(await storage.storeLibraryFile(local, 'doc.json'), {
      stored: 'disk',
    });
    assert.equal(fs.existsSync(local), true);
    const opened = await storage.openLibraryFile('doc.json');
    assert.equal(opened.source, 'disk');
    assert.equal(await streamText(opened.stream), 'payload');
    assert.equal(await storage.openLibraryFile('nope.json'), null);
    assert.equal(await storage.libraryFileExists('doc.json'), true);
    assert.equal(await storage.libraryFileExists('nope.json'), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('openLibraryFile reads disk first and falls through to R2', async () => {
  const { dir, libraryDir } = scratchLibrary();
  try {
    const transport = fakeTransport();
    transport.objects.set('library/both.json', Buffer.from('r2-copy'));
    const storage = createLibraryStorage({ libraryDir, transport, env: {} });
    const local = path.join(libraryDir, 'both.json');
    fs.writeFileSync(local, 'disk-copy');
    // Disk hit: R2 is never consulted for the body.
    const diskHit = await storage.openLibraryFile('both.json');
    assert.equal(diskHit.source, 'disk');
    assert.equal(await streamText(diskHit.stream), 'disk-copy');
    assert.equal(transport.calls.get, 0);
    // Disk miss: R2 serves it.
    fs.rmSync(local);
    const r2Hit = await storage.openLibraryFile('both.json');
    assert.equal(r2Hit.source, 'r2');
    assert.equal(r2Hit.size, 7);
    assert.equal(await streamText(r2Hit.stream), 'r2-copy');
    // Both miss: null (the server's 404).
    assert.equal(await storage.openLibraryFile('ghost.json'), null);
    // Existence spans both homes.
    assert.equal(await storage.libraryFileExists('both.json'), true);
    assert.equal(await storage.libraryFileExists('ghost.json'), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('facade honours a custom key prefix', async () => {
  const { dir, libraryDir } = scratchLibrary();
  try {
    const transport = fakeTransport();
    const storage = createLibraryStorage({
      libraryDir,
      transport,
      env: {},
      prefix: 'solves',
    });
    const local = path.join(libraryDir, 'x.json');
    fs.writeFileSync(local, 'x');
    await storage.storeLibraryFile(local, 'x.json');
    assert.equal(transport.objects.has('solves/x.json'), true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// --- Server level: a meta-only entry still lists (issue #58) -----------------

const serverDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'plo-storage-server-'));
process.env.DATA_DIR = serverDataDir;
for (const name of ['R2_ENDPOINT', 'R2_BUCKET', 'R2_ACCESS_KEY_ID', 'R2_SECRET_ACCESS_KEY']) {
  delete process.env[name];
}
const serverLibraryDir = path.join(serverDataDir, 'library');
fs.mkdirSync(serverLibraryDir, { recursive: true });

// Payload lives "only in R2": sidecar present (with the size the
// settle path recorded), document absent from disk.
fs.writeFileSync(
  path.join(serverLibraryDir, 'offbox1.meta.json'),
  JSON.stringify(
    {
      id: 'offbox1',
      name: 'Catalog · 6max-btn-vs-bb-as-ks-7s-flop',
      kind: 'flop',
      street: 'flop',
      board: 'As Ks 7s',
      spot_id: '6max-btn-vs-bb-as-ks-7s-flop',
      nash_distance_pct: 0.596735,
      iterations: 3000,
      finished_at: '2026-11-29T13:28:00.000Z',
      split: true,
      split_parts_present: 49,
      size_bytes: 336860,
    },
    null,
    2,
  ),
);
// A normal on-disk entry for contrast.
fs.writeFileSync(
  path.join(serverLibraryDir, 'ondisk1.json'),
  JSON.stringify({ board: 'Qs Jd Tc', iterations: 10, exploitability: { nash_distance_pct: 0.5 } }),
);

let server;
let baseUrl = '';

before(async () => {
  ({ server } = await import('./server.mjs'));
  await new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      baseUrl = `http://127.0.0.1:${server.address().port}`;
      resolve();
    });
  });
});

after(async () => {
  await new Promise((resolve) => server.close(() => resolve()));
  fs.rmSync(serverDataDir, { recursive: true, force: true });
});

test('library list includes a meta-only (R2-resident) entry with its recorded size', async () => {
  const res = await fetch(`${baseUrl}/api/library`);
  assert.equal(res.status, 200);
  const { library } = await res.json();
  const byId = new Map(library.map((item) => [item.id, item]));
  const offbox = byId.get('offbox1');
  assert.ok(offbox, 'meta-only entry must list');
  assert.equal(offbox.board, 'As Ks 7s');
  assert.equal(offbox.nash_distance_pct, 0.596735);
  assert.equal(offbox.size_bytes, 336860);
  assert.ok(byId.has('ondisk1'), 'on-disk entry must still list');
});

test('GET /api/library/:id serves the on-disk doc and 404s the absent one', async () => {
  const ok = await fetch(`${baseUrl}/api/library/ondisk1`);
  assert.equal(ok.status, 200);
  const doc = await ok.json();
  assert.equal(doc.board, 'Qs Jd Tc');
  // R2 is unconfigured in this test process, so the off-box document
  // exists nowhere reachable: the historical 404 stands.
  const missing = await fetch(`${baseUrl}/api/library/offbox1`);
  assert.equal(missing.status, 404);
});
