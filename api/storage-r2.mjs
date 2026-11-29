// Minimal Cloudflare R2 (S3-compatible) client — issue #58.
//
// R2 speaks the S3 API with AWS Signature Version 4. This module
// implements just the four operations the library storage facade
// needs (PUT / GET / HEAD / DELETE one object) with Node built-ins
// only: node:crypto for the signature, node:http(s) for transport.
//
// PUTs sign with UNSIGNED-PAYLOAD (x-amz-content-sha256:
// UNSIGNED-PAYLOAD): the payload hash is never computed, so a
// ~100 MB turn part streams from disk to the bucket without being
// buffered or hashed in memory. R2 accepts unsigned payloads over
// HTTPS, which is the only transport used here.
//
// Errors are R2Error with a numeric .status (the HTTP status, or 0
// for a transport failure) so callers can tell a 404 (object simply
// absent) from a real failure.

import { createHash, createHmac } from 'node:crypto';
import http from 'node:http';
import https from 'node:https';
import { pipeline } from 'node:stream/promises';

export class R2Error extends Error {
  constructor(status, message) {
    super(message);
    this.name = 'R2Error';
    this.status = status;
  }
}

// --- Configuration -----------------------------------------------------------

/**
 * R2 configuration from an env-shaped object, or null when any of the
 * four required values is missing/blank. R2_KEY_PREFIX is optional
 * (default "library"); an explicitly empty prefix is honoured.
 */
export function r2ConfigFromEnv(env = process.env) {
  const endpoint = String(env.R2_ENDPOINT ?? '').trim().replace(/\/+$/, '');
  const bucket = String(env.R2_BUCKET ?? '').trim();
  const accessKeyId = String(env.R2_ACCESS_KEY_ID ?? '').trim();
  const secretAccessKey = String(env.R2_SECRET_ACCESS_KEY ?? '').trim();
  if (!endpoint || !bucket || !accessKeyId || !secretAccessKey) return null;
  let prefix = env.R2_KEY_PREFIX ?? 'library';
  prefix = String(prefix).replace(/^\/+|\/+$/g, '');
  return { endpoint, bucket, accessKeyId, secretAccessKey, prefix };
}

/** True when the env carries a complete R2 configuration. */
export function r2Configured(env = process.env) {
  return r2ConfigFromEnv(env) !== null;
}

// --- SigV4 core (pure; exported for the known-answer test) -------------------

function sha256Hex(data) {
  return createHash('sha256').update(data).digest('hex');
}

function hmacSha256(key, data) {
  return createHmac('sha256', key).update(data).digest();
}

/** The SigV4 signing key: HMAC chain secret -> date -> region -> service. */
export function deriveSigningKey(secretAccessKey, dateStamp, region, service) {
  const kDate = hmacSha256(`AWS4${secretAccessKey}`, dateStamp);
  const kRegion = hmacSha256(kDate, region);
  const kService = hmacSha256(kRegion, service);
  return hmacSha256(kService, 'aws4_request');
}

/**
 * Sign one request. `headers` is a plain object of the headers to
 * sign (must include host and x-amz-date); header names are matched
 * case-insensitively and canonicalised per the SigV4 rules (sorted,
 * values trimmed with sequential spaces collapsed). `payloadHash` is
 * the hex sha256 of the payload, or the literal 'UNSIGNED-PAYLOAD'.
 * Returns { authorization, canonicalRequest, stringToSign, signature }.
 */
export function sigv4Sign({
  method,
  host,
  path: uri,
  query = '',
  headers = {},
  payloadHash,
  accessKeyId,
  secretAccessKey,
  region,
  service,
  date,
}) {
  const amzDate = date instanceof Date ? formatAmzDate(date) : String(date);
  const dateStamp = amzDate.slice(0, 8);
  const all = { ...headers };
  const lowerNames = Object.keys(all).map((n) => n.toLowerCase());
  if (!lowerNames.includes('host')) all.host = host;
  if (!lowerNames.includes('x-amz-date')) all['x-amz-date'] = amzDate;
  const entries = Object.entries(all)
    .map(([name, value]) => [
      name.toLowerCase(),
      String(value).trim().replace(/\s+/g, ' '),
    ])
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  const canonicalHeaders = entries.map(([n, v]) => `${n}:${v}\n`).join('');
  const signedHeaders = entries.map(([n]) => n).join(';');
  const canonicalRequest = [
    method.toUpperCase(),
    uri,
    query,
    canonicalHeaders,
    signedHeaders,
    payloadHash,
  ].join('\n');
  const scope = `${dateStamp}/${region}/${service}/aws4_request`;
  const stringToSign = [
    'AWS4-HMAC-SHA256',
    amzDate,
    scope,
    sha256Hex(canonicalRequest),
  ].join('\n');
  const signature = createHmac(
    'sha256',
    deriveSigningKey(secretAccessKey, dateStamp, region, service),
  )
    .update(stringToSign)
    .digest('hex');
  return {
    authorization:
      `AWS4-HMAC-SHA256 Credential=${accessKeyId}/${scope}, ` +
      `SignedHeaders=${signedHeaders}, Signature=${signature}`,
    canonicalRequest,
    stringToSign,
    signature,
    signedHeaders,
  };
}

function formatAmzDate(date) {
  // YYYYMMDDTHHMMSSZ in UTC, from the ISO string's punctuation-free form.
  return date.toISOString().replace(/[-:]/g, '').replace(/\.\d{3}/, '');
}

/** Encode one object key as a canonical URI path suffix (per-segment). */
function encodeKeyPath(key) {
  return key.split('/').map((seg) => encodeURIComponent(seg)).join('/');
}

// --- Client ------------------------------------------------------------------

/**
 * Create an R2 client from env, or return null when R2 is not
 * configured. The client speaks path-style URLs:
 *   <endpoint>/<bucket>/<key>
 * which R2's S3 API accepts. Region is 'auto' (R2's only region).
 *
 * Methods:
 *   put(key, body, contentLength)  body: Buffer or Readable stream.
 *   get(key)  -> { stream, size }  (throws R2Error, .status 404 when absent)
 *   head(key) -> { exists, size }  (never throws on 404)
 *   delete(key)                    (a 404 counts as success)
 */
export function createR2Client(env = process.env) {
  const cfg = r2ConfigFromEnv(env);
  if (!cfg) return null;
  const endpointUrl = new URL(cfg.endpoint);
  const transport = endpointUrl.protocol === 'http:' ? http : https;

  // Build one signed request: x-amz-date is fixed FIRST and passed to
  // the signer as a header, so the value sent is the value signed.
  function buildRequest(method, key, extraHeaders = {}) {
    const path = `/${encodeURIComponent(cfg.bucket)}/${encodeKeyPath(key)}`;
    const amzDate = formatAmzDate(new Date());
    const headers = {
      'x-amz-date': amzDate,
      'x-amz-content-sha256': 'UNSIGNED-PAYLOAD',
      ...extraHeaders,
    };
    const { authorization } = sigv4Sign({
      method,
      host: endpointUrl.host,
      path,
      headers,
      payloadHash: 'UNSIGNED-PAYLOAD',
      accessKeyId: cfg.accessKeyId,
      secretAccessKey: cfg.secretAccessKey,
      region: 'auto',
      service: 's3',
      date: amzDate,
    });
    headers.authorization = authorization;
    return { path, headers };
  }

  function rawRequest(method, key, { body, contentLength } = {}) {
    const { path, headers } = buildRequest(method, key);
    if (typeof contentLength === 'number') {
      headers['content-length'] = String(contentLength);
    }
    return new Promise((resolve, reject) => {
      const req = transport.request(
        {
          protocol: endpointUrl.protocol,
          hostname: endpointUrl.hostname,
          port: endpointUrl.port || undefined,
          method,
          path,
          headers,
        },
        (res) => resolve({ req, res }),
      );
      req.on('error', (err) =>
        reject(new R2Error(0, `R2 ${method} ${key}: ${err.message}`)),
      );
      if (body === undefined || body === null) {
        req.end();
      } else if (Buffer.isBuffer(body)) {
        req.end(body);
      } else {
        pipeline(body, req).catch((err) =>
          reject(
            err instanceof R2Error
              ? err
              : new R2Error(0, `R2 ${method} ${key}: ${err.message}`),
          ),
        );
      }
    });
  }

  async function readErrorBody(res) {
    try {
      const chunks = [];
      for await (const chunk of res) {
        chunks.push(chunk);
        if (Buffer.concat(chunks).length > 8192) break;
      }
      return Buffer.concat(chunks).toString('utf8').slice(0, 512);
    } catch {
      return '';
    }
  }

  return {
    config: cfg,

    async put(key, body, contentLength) {
      const { res } = await rawRequest('PUT', key, { body, contentLength });
      if (res.statusCode < 200 || res.statusCode >= 300) {
        const detail = await readErrorBody(res);
        throw new R2Error(
          res.statusCode,
          `R2 PUT ${key} failed with HTTP ${res.statusCode}${detail ? `: ${detail}` : ''}`,
        );
      }
      res.resume();
      return { status: res.statusCode };
    },

    async get(key) {
      const { res } = await rawRequest('GET', key);
      if (res.statusCode === 404) {
        res.resume();
        throw new R2Error(404, `R2 GET ${key}: not found`);
      }
      if (res.statusCode < 200 || res.statusCode >= 300) {
        const detail = await readErrorBody(res);
        throw new R2Error(
          res.statusCode,
          `R2 GET ${key} failed with HTTP ${res.statusCode}${detail ? `: ${detail}` : ''}`,
        );
      }
      const size = Number(res.headers['content-length'] ?? NaN);
      return { stream: res, size: Number.isFinite(size) ? size : null };
    },

    async head(key) {
      const { res } = await rawRequest('HEAD', key);
      res.resume();
      if (res.statusCode === 404) return { exists: false, size: null };
      if (res.statusCode < 200 || res.statusCode >= 300) {
        throw new R2Error(
          res.statusCode,
          `R2 HEAD ${key} failed with HTTP ${res.statusCode}`,
        );
      }
      const size = Number(res.headers['content-length'] ?? NaN);
      return { exists: true, size: Number.isFinite(size) ? size : null };
    },

    async delete(key) {
      const { res } = await rawRequest('DELETE', key);
      res.resume();
      if (res.statusCode === 404) return { status: 404 };
      if (res.statusCode < 200 || res.statusCode >= 300) {
        throw new R2Error(
          res.statusCode,
          `R2 DELETE ${key} failed with HTTP ${res.statusCode}`,
        );
      }
      return { status: res.statusCode };
    },
  };
}
