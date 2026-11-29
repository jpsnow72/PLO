// Library payload storage facade — issue #58.
//
// The library directory holds two kinds of files: meta sidecars
// (<id>.meta.json), which ALWAYS stay on local disk (the library list
// is built from them, issue #55), and payload files (solve documents
// and split turn parts), which are large — a split flop is ~2-5 GB
// across ~50 files. This facade is the one place that decides where a
// payload lives:
//
//   - R2 configured (R2_* env present): a stored payload is uploaded
//     to Cloudflare R2, verified there by HEAD (size must match), and
//     only then deleted locally. Reads are read-through: local disk
//     first, R2 second.
//   - R2 not configured: everything is a disk no-op — behaviour is
//     byte-for-byte the pre-#58 server.
//
// Failure rule (load-bearing): an upload or verification failure
// NEVER loses a solve. storeLibraryFile keeps the local copy and
// reports { stored: 'disk', warning } instead of throwing.
//
// Object keys are `<prefix>/<filename>` with the prefix from
// R2_KEY_PREFIX (default "library").

import { createReadStream } from 'node:fs';
import { promises as fs } from 'node:fs';
import path from 'node:path';
import { createR2Client, r2ConfigFromEnv } from './storage-r2.mjs';

/**
 * Create the facade for one library directory.
 *
 * @param {object} args
 * @param {string} args.libraryDir  the local library directory
 * @param {object} [args.env]       env source for R2 config (default process.env)
 * @param {object|null} [args.transport]  an R2-client-shaped object
 *   ({ put, get, head, delete }) or null to force disk-only. Default:
 *   built from env via createR2Client (null when unconfigured). Tests
 *   inject a fake transport here.
 * @param {string} [args.prefix]    key prefix override (default: from
 *   env R2_KEY_PREFIX, else "library")
 */
export function createLibraryStorage({
  libraryDir,
  env = process.env,
  transport,
  prefix,
} = {}) {
  if (!libraryDir) throw new Error('createLibraryStorage: libraryDir is required');
  const client = transport !== undefined ? transport : createR2Client(env);
  const cfg = r2ConfigFromEnv(env);
  const keyPrefix =
    prefix !== undefined ? String(prefix).replace(/^\/+|\/+$/g, '') : (cfg?.prefix ?? 'library');

  function keyFor(filename) {
    return keyPrefix ? `${keyPrefix}/${filename}` : filename;
  }

  function localPath(filename) {
    return path.join(libraryDir, filename);
  }

  return {
    /** True when payloads can be off-loaded to R2. */
    configured: client !== null && client !== undefined,

    keyFor,

    /**
     * Move one payload file off-box. Returns { stored: 'r2', size }
     * after a HEAD-verified upload (local copy deleted), or
     * { stored: 'disk' } when R2 is unconfigured, or
     * { stored: 'disk', warning } when the upload/verify failed and
     * the local copy was kept. Never throws for R2 failures.
     */
    async storeLibraryFile(localFilePath, filename) {
      if (!client) return { stored: 'disk' };
      try {
        const stat = await fs.stat(localFilePath);
        if (!stat.isFile()) return { stored: 'disk', warning: `${filename} is not a file` };
        const bodyStream = createReadStream(localFilePath);
        // The facade owns this stream: if the transport throws before
        // consuming it (or errors mid-flight), an unconsumed fs stream
        // must never surface an unhandled 'error' (e.g. the file being
        // cleaned up later) and crash the process. The put's own
        // rejection is the failure report; the stream is destroyed on
        // the way out.
        bodyStream.on('error', () => {});
        try {
          await client.put(keyFor(filename), bodyStream, stat.size);
        } catch (err) {
          bodyStream.destroy();
          throw err;
        }
        const head = await client.head(keyFor(filename));
        if (!head.exists || head.size !== stat.size) {
          throw new Error(
            `R2 verify failed for ${filename}: head size ${head.size} != local size ${stat.size}`,
          );
        }
        await fs.rm(localFilePath, { force: true });
        return { stored: 'r2', size: stat.size };
      } catch (err) {
        return {
          stored: 'disk',
          warning: err instanceof Error ? err.message : String(err),
        };
      }
    },

    /**
     * Open a payload for reading, disk first then R2. Returns
     * { stream, size, source: 'disk'|'r2' } or null when the payload
     * exists in neither place. A non-404 R2 failure propagates (the
     * caller turns it into its usual error response).
     */
    async openLibraryFile(filename) {
      const full = localPath(filename);
      try {
        const stat = await fs.stat(full);
        if (stat.isFile()) {
          return { stream: createReadStream(full), size: stat.size, source: 'disk' };
        }
      } catch {
        // Not on disk — fall through to R2.
      }
      if (!client) return null;
      try {
        const got = await client.get(keyFor(filename));
        return { stream: got.stream, size: got.size ?? null, source: 'r2' };
      } catch (err) {
        if (err && err.status === 404) return null;
        throw err;
      }
    },

    /** True when the payload exists on local disk OR in R2. */
    async libraryFileExists(filename) {
      try {
        await fs.access(localPath(filename));
        return true;
      } catch {
        // Not on disk — check R2 below.
      }
      if (!client) return false;
      const head = await client.head(keyFor(filename));
      return head.exists === true;
    },
  };
}
