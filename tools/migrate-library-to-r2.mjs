#!/usr/bin/env node
// Migrate the local solve library's payload files to Cloudflare R2
// (issue #58). Meta sidecars (<id>.meta.json) always stay on disk —
// the library list is built from them; everything else in the
// library directory is a payload (solve documents <id>.json and
// split turn parts <id>.turn-<Card>.json[.br]).
//
// For each payload file:
//   - R2 already holds the key with the SAME size  -> delete the
//     local copy, report "already".
//   - Otherwise upload (streaming), HEAD-verify the size, then
//     delete the local copy, report "moved".
//   - Any failure leaves the local copy in place and reports
//     "FAILED" — a solve is never lost to a migration error.
//
// Idempotent and resumable: re-running skips what already moved
// (the local file is gone) and recognises same-size objects.
//
// Usage (on the API host, with the API's env):
//   node tools/migrate-library-to-r2.mjs [--dry-run]
// Env: DATA_DIR (default: the server's own default, api/data),
// R2_ENDPOINT, R2_BUCKET, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY,
// R2_KEY_PREFIX (default "library").
//
// Exit code: 0 when every payload is stored (or dry-run), 1 on any
// failure or when R2 is not configured.

import { createReadStream } from 'node:fs';
import { promises as fs } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createR2Client, r2ConfigFromEnv } from '../api/storage-r2.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const DATA_DIR = process.env.DATA_DIR ?? path.resolve(HERE, '..', 'api', 'data');
const LIBRARY_DIR = path.join(DATA_DIR, 'library');
const dryRun = process.argv.includes('--dry-run');

function isPayloadFile(name) {
  return !name.endsWith('.meta.json') && !name.includes('.tmp-');
}

// Coordinator addendum (gate fix-forward): when a solve document
// (<id>.json, not a turn part) leaves the disk, record its byte size in
// the meta sidecar so listLibrary keeps reporting the same size_bytes
// it reported from the on-disk stat. Parts need no record — the list
// only ever sized the document file.
async function recordDocSize(name, size) {
  if (name.includes('.turn-') || !name.endsWith('.json')) return;
  const id = name.slice(0, -'.json'.length);
  const metaPath = path.join(LIBRARY_DIR, `${id}.meta.json`);
  try {
    const meta = JSON.parse(await fs.readFile(metaPath, 'utf8'));
    if (meta.size_bytes !== size) {
      meta.size_bytes = size;
      await fs.writeFile(metaPath, JSON.stringify(meta, null, 2) + '\n');
    }
  } catch {
    // No sidecar (or unreadable): nothing to record into.
  }
}

async function main() {
  const cfg = r2ConfigFromEnv(process.env);
  const client = createR2Client(process.env);
  if (!client) {
    console.error(
      'R2 is not configured: set R2_ENDPOINT, R2_BUCKET, R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY.',
    );
    process.exit(1);
  }
  const prefix = cfg.prefix ? `${cfg.prefix}/` : '';
  let files = [];
  try {
    files = (await fs.readdir(LIBRARY_DIR)).filter(isPayloadFile).sort();
  } catch {
    console.error(`No library directory at ${LIBRARY_DIR} — nothing to migrate.`);
    return;
  }
  console.log(
    `${dryRun ? '[dry-run] ' : ''}Migrating ${files.length} payload file(s) from ${LIBRARY_DIR} to bucket ${cfg.bucket} (prefix "${cfg.prefix}")`,
  );
  let moved = 0;
  let already = 0;
  let failed = 0;
  let bytesFreed = 0;
  for (const name of files) {
    const localPath = path.join(LIBRARY_DIR, name);
    const key = `${prefix}${name}`;
    try {
      const stat = await fs.stat(localPath);
      if (!stat.isFile()) continue;
      const head = await client.head(key);
      if (head.exists && head.size === stat.size) {
        if (!dryRun) {
          await recordDocSize(name, stat.size);
          await fs.rm(localPath, { force: true });
        }
        already += 1;
        bytesFreed += stat.size;
        console.log(`already  ${name} (${stat.size} bytes)`);
        continue;
      }
      if (dryRun) {
        moved += 1;
        console.log(`would-move  ${name} (${stat.size} bytes)`);
        continue;
      }
      await client.put(key, createReadStream(localPath), stat.size);
      const verify = await client.head(key);
      if (!verify.exists || verify.size !== stat.size) {
        throw new Error(
          `verify failed: R2 size ${verify.size} != local size ${stat.size}`,
        );
      }
      await recordDocSize(name, stat.size);
      await fs.rm(localPath, { force: true });
      moved += 1;
      bytesFreed += stat.size;
      console.log(`moved  ${name} (${stat.size} bytes)`);
    } catch (err) {
      failed += 1;
      console.log(`FAILED  ${name}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }
  console.log(
    `Summary: ${moved} ${dryRun ? 'would move' : 'moved'}, ${already} already in R2, ${failed} failed, ${bytesFreed} bytes ${dryRun ? 'would be freed' : 'freed'}.`,
  );
  if (failed > 0) process.exit(1);
}

await main();
