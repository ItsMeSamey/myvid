#!/usr/bin/env bun

import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { spawn } from 'node:child_process';
import { createReadStream, createWriteStream } from 'node:fs';
import { mkdir, mkdtemp, open, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join, relative, sep } from 'node:path';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import type { ReadableStream as NodeReadableStream } from 'node:stream/web';
import { fileURLToPath } from 'node:url';
import { createInflateRaw } from 'node:zlib';
import { bridgeNonSeekableStream, ConsumerClosedError } from './restream.ts';

const EOCD_SIGNATURE = 0x06054b50;
const ZIP64_EOCD_SIGNATURE = 0x06064b50;
const ZIP64_LOCATOR_SIGNATURE = 0x07064b50;
const CENTRAL_SIGNATURE = 0x02014b50;
const LOCAL_SIGNATURE = 0x04034b50;
const DATA_DESCRIPTOR_SIGNATURE = 0x08074b50;
const MAX_EOCD_SIZE = 22 + 0xffff;

interface ZipEntry {
  readonly name: string;
  readonly flags: number;
  readonly method: number;
  readonly crc32: number;
  readonly compressedSize: number;
  readonly size: number;
  readonly localHeaderOffset: number;
  readonly directory: boolean;
}

interface ZipIndex {
  readonly archiveSize: number;
  readonly entries: ReadonlyMap<string, ZipEntry>;
}

interface ZipSource {
  readonly archiveUrl: URL;
  readonly dataOffsetPromises: Map<string, Promise<number>>;
}

export interface ZipServerOptions {
  readonly archiveUrl: URL;
  readonly archiveName?: string | null;
  readonly companionArchives?: readonly {
    readonly archiveUrl: URL;
    readonly archiveName: string;
  }[];
  readonly host?: string;
  readonly port?: number;
}

export interface ZipServedFile {
  readonly name: string;
  readonly url: string;
  readonly method: number;
  readonly size: number;
}

export interface ZipServerStats {
  readonly backend: 'indexed' | 'streaming' | 'extracted';
  readonly archiveSize: number | null;
  readonly cacheBytes: number;
  readonly entryCount: number;
  readonly completedEntries: number;
  readonly growingEntries: number;
  readonly cacheDirectory: string | null;
}

export interface RunningZipServer {
  readonly server: Server;
  readonly baseUrl: string;
  readonly files: readonly ZipServedFile[];
  readonly entryCount: number;
  readonly archiveSize: number;
  readonly stats: ZipServerStats;
}

export interface StreamingZipServerOptions {
  readonly stream: Readable;
  readonly label?: string;
  readonly host?: string;
  readonly port?: number;
  readonly onEntry?: (file: StreamingZipServedFile) => void;
}

export interface StreamingZipServedFile {
  readonly name: string;
  readonly url: string;
  readonly method: number;
  readonly size: number | null;
  readonly complete: boolean;
}

export interface RunningStreamingZipServer {
  readonly server: Server;
  readonly baseUrl: string;
  readonly files: readonly StreamingZipServedFile[];
  readonly done: Promise<void>;
  readonly stats: ZipServerStats;
}

export interface RunningAutoZipServer {
  readonly server: Server;
  readonly baseUrl: string;
  readonly files: readonly StreamingZipServedFile[];
  readonly streaming: boolean;
  readonly entryCount: number | null;
  readonly archiveSize: number | null;
  readonly done: Promise<void>;
  readonly stats: ZipServerStats;
}

interface Zip64Extra {
  readonly size?: number;
  readonly compressedSize?: number;
  readonly localHeaderOffset?: number;
}

interface ByteRange {
  readonly start: number;
  readonly end: number;
}

function readU16(buffer: Buffer, offset: number): number {
  return buffer.readUInt16LE(offset);
}

function readU32(buffer: Buffer, offset: number): number {
  return buffer.readUInt32LE(offset);
}

function readU64(buffer: Buffer, offset: number): number {
  const value = buffer.readBigUInt64LE(offset);
  if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
    throw new Error(`ZIP offset or size exceeds JavaScript's safe integer range: ${value}`);
  }
  return Number(value);
}

function parseContentRange(value: string | null): { start: number; end: number; size: number } | null {
  if (value === null) return null;
  const match = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(value);
  if (match === null) return null;

  const start = Number(match[1]);
  const end = Number(match[2]);
  const size = Number(match[3]);
  if (![start, end, size].every(Number.isSafeInteger)) return null;
  return { start, end, size };
}

async function requireRangeResponse(source: ZipSource, start: number, end: number): Promise<Response> {
  const response = await fetch(source.archiveUrl, {
    redirect: 'follow',
    headers: {
      Range: `bytes=${start}-${end}`,
      'Accept-Encoding': 'identity',
    },
  });

  if (response.status !== 206) {
    await response.body?.cancel();
    throw new Error(
      `Remote server must support HTTP byte ranges. Requested ${start}-${end}, received HTTP ${response.status}.`,
    );
  }

  const encoding = response.headers.get('content-encoding');
  if (encoding !== null && encoding.toLowerCase() !== 'identity') {
    await response.body?.cancel();
    throw new Error(`Remote server applied Content-Encoding ${encoding}; byte offsets would be invalid.`);
  }

  const range = parseContentRange(response.headers.get('content-range'));
  if (range === null || range.start !== start || range.end !== end) {
    await response.body?.cancel();
    throw new Error(`Remote server returned an invalid Content-Range for ${start}-${end}.`);
  }

  return response;
}

async function getArchiveSize(source: ZipSource): Promise<number> {
  try {
    const response = await fetch(source.archiveUrl, {
      method: 'HEAD',
      redirect: 'follow',
      headers: { 'Accept-Encoding': 'identity' },
    });
    const encoding = response.headers.get('content-encoding');
    const size = Number(response.headers.get('content-length'));
    if (
      response.ok &&
      (encoding === null || encoding.toLowerCase() === 'identity') &&
      Number.isSafeInteger(size) &&
      size > 0
    ) {
      return size;
    }
  } catch {
    // A one-byte range request below is the authoritative fallback.
  }

  const response = await fetch(source.archiveUrl, {
    redirect: 'follow',
    headers: {
      Range: 'bytes=0-0',
      'Accept-Encoding': 'identity',
    },
  });

  try {
    if (response.status !== 206) {
      throw new Error(`Remote server does not support HTTP byte ranges; received HTTP ${response.status}.`);
    }
    const range = parseContentRange(response.headers.get('content-range'));
    if (range === null || range.start !== 0 || range.end !== 0 || range.size <= 0) {
      throw new Error('Remote server did not report a valid archive size in Content-Range.');
    }
    return range.size;
  } finally {
    await response.body?.cancel();
  }
}

async function fetchRange(source: ZipSource, start: number, end: number): Promise<Buffer> {
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end < start) {
    throw new Error(`Invalid remote byte range ${start}-${end}.`);
  }

  const response = await requireRangeResponse(source, start, end);
  const data = Buffer.from(await response.arrayBuffer());
  const expectedSize = end - start + 1;
  if (data.length !== expectedSize) {
    throw new Error(`Short range response: expected ${expectedSize} bytes, received ${data.length}.`);
  }
  return data;
}

function findEocd(buffer: Buffer): number {
  for (let offset = buffer.length - 22; offset >= 0; offset -= 1) {
    if (readU32(buffer, offset) !== EOCD_SIGNATURE) continue;
    const commentLength = readU16(buffer, offset + 20);
    if (offset + 22 + commentLength === buffer.length) return offset;
  }
  return -1;
}

function parseZip64Extra(
  extra: Buffer,
  needsSize: boolean,
  needsCompressedSize: boolean,
  needsLocalHeaderOffset: boolean,
): Zip64Extra {
  let offset = 0;

  while (offset + 4 <= extra.length) {
    const id = readU16(extra, offset);
    const length = readU16(extra, offset + 2);
    offset += 4;
    const end = offset + length;
    if (end > extra.length) break;

    if (id === 0x0001) {
      let cursor = offset;
      let size: number | undefined;
      let compressedSize: number | undefined;
      let localHeaderOffset: number | undefined;

      if (needsSize) {
        if (cursor + 8 > end) throw new Error('Truncated ZIP64 uncompressed size.');
        size = readU64(extra, cursor);
        cursor += 8;
      }
      if (needsCompressedSize) {
        if (cursor + 8 > end) throw new Error('Truncated ZIP64 compressed size.');
        compressedSize = readU64(extra, cursor);
        cursor += 8;
      }
      if (needsLocalHeaderOffset) {
        if (cursor + 8 > end) throw new Error('Truncated ZIP64 local header offset.');
        localHeaderOffset = readU64(extra, cursor);
      }

      return { size, compressedSize, localHeaderOffset };
    }

    offset = end;
  }

  return {};
}

function decodeZipName(nameBytes: Buffer, utf8: boolean): string {
  // UTF-8 is standard for modern ZIPs. latin1 is a byte-preserving fallback
  // for legacy archives whose names are not marked UTF-8.
  return nameBytes.toString(utf8 ? 'utf8' : 'latin1');
}

async function buildZipIndex(source: ZipSource): Promise<ZipIndex> {
  const archiveSize = await getArchiveSize(source);
  const tailSize = Math.min(archiveSize, MAX_EOCD_SIZE + 20);
  const tailStart = archiveSize - tailSize;
  const tail = await fetchRange(source, tailStart, archiveSize - 1);
  const eocdOffsetInTail = findEocd(tail);

  if (eocdOffsetInTail < 0) {
    throw new Error('ZIP end-of-central-directory record was not found.');
  }

  let totalEntries = readU16(tail, eocdOffsetInTail + 10);
  let centralDirectorySize = readU32(tail, eocdOffsetInTail + 12);
  let centralDirectoryOffset = readU32(tail, eocdOffsetInTail + 16);

  const needsZip64 =
    totalEntries === 0xffff ||
    centralDirectorySize === 0xffffffff ||
    centralDirectoryOffset === 0xffffffff;

  if (needsZip64) {
    const eocdAbsoluteOffset = tailStart + eocdOffsetInTail;
    const locatorAbsoluteOffset = eocdAbsoluteOffset - 20;
    if (locatorAbsoluteOffset < 0) throw new Error('ZIP64 locator offset is invalid.');

    const locator = await fetchRange(source, locatorAbsoluteOffset, locatorAbsoluteOffset + 19);
    if (readU32(locator, 0) !== ZIP64_LOCATOR_SIGNATURE) {
      throw new Error('ZIP64 locator was not found immediately before the EOCD record.');
    }

    const zip64EocdOffset = readU64(locator, 8);
    const zip64Eocd = await fetchRange(source, zip64EocdOffset, zip64EocdOffset + 55);
    if (readU32(zip64Eocd, 0) !== ZIP64_EOCD_SIGNATURE) {
      throw new Error('Invalid ZIP64 end-of-central-directory record.');
    }

    totalEntries = readU64(zip64Eocd, 32);
    centralDirectorySize = readU64(zip64Eocd, 40);
    centralDirectoryOffset = readU64(zip64Eocd, 48);
  }

  if (
    centralDirectoryOffset < 0 ||
    centralDirectorySize < 0 ||
    centralDirectoryOffset + centralDirectorySize > archiveSize
  ) {
    throw new Error('Central directory lies outside the remote ZIP.');
  }

  const centralDirectory =
    centralDirectorySize === 0
      ? Buffer.alloc(0)
      : await fetchRange(
          source,
          centralDirectoryOffset,
          centralDirectoryOffset + centralDirectorySize - 1,
        );

  const entries = new Map<string, ZipEntry>();
  let cursor = 0;

  for (let index = 0; index < totalEntries; index += 1) {
    if (cursor + 46 > centralDirectory.length || readU32(centralDirectory, cursor) !== CENTRAL_SIGNATURE) {
      throw new Error(`Invalid central-directory entry at index ${index}.`);
    }

    const flags = readU16(centralDirectory, cursor + 8);
    const method = readU16(centralDirectory, cursor + 10);
    const crc32 = readU32(centralDirectory, cursor + 16);
    let compressedSize = readU32(centralDirectory, cursor + 20);
    let size = readU32(centralDirectory, cursor + 24);
    const nameLength = readU16(centralDirectory, cursor + 28);
    const extraLength = readU16(centralDirectory, cursor + 30);
    const commentLength = readU16(centralDirectory, cursor + 32);
    let localHeaderOffset = readU32(centralDirectory, cursor + 42);

    const nameStart = cursor + 46;
    const extraStart = nameStart + nameLength;
    const recordEnd = extraStart + extraLength + commentLength;
    if (recordEnd > centralDirectory.length) throw new Error('Truncated central directory.');

    const nameBytes = centralDirectory.subarray(nameStart, extraStart);
    const extra = centralDirectory.subarray(extraStart, extraStart + extraLength);
    const name = decodeZipName(nameBytes, (flags & 0x0800) !== 0);

    const zip64 = parseZip64Extra(
      extra,
      size === 0xffffffff,
      compressedSize === 0xffffffff,
      localHeaderOffset === 0xffffffff,
    );

    if (size === 0xffffffff) size = zip64.size ?? Number.NaN;
    if (compressedSize === 0xffffffff) compressedSize = zip64.compressedSize ?? Number.NaN;
    if (localHeaderOffset === 0xffffffff) {
      localHeaderOffset = zip64.localHeaderOffset ?? Number.NaN;
    }

    if (![size, compressedSize, localHeaderOffset].every(Number.isSafeInteger)) {
      throw new Error(`Invalid ZIP64 metadata for ${JSON.stringify(name)}.`);
    }

    entries.set(name, {
      name,
      flags,
      method,
      crc32,
      compressedSize,
      size,
      localHeaderOffset,
      directory: name.endsWith('/'),
    });

    cursor = recordEnd;
  }

  return { archiveSize, entries };
}

async function getEntryDataOffset(source: ZipSource, entry: ZipEntry): Promise<number> {
  const fixedHeader = await fetchRange(source, entry.localHeaderOffset, entry.localHeaderOffset + 29);
  if (readU32(fixedHeader, 0) !== LOCAL_SIGNATURE) {
    throw new Error(`Invalid local file header for ${JSON.stringify(entry.name)}.`);
  }

  const nameLength = readU16(fixedHeader, 26);
  const extraLength = readU16(fixedHeader, 28);
  return entry.localHeaderOffset + 30 + nameLength + extraLength;
}

function getContentType(name: string): string {
  const dot = name.lastIndexOf('.');
  const extension = dot < 0 ? '' : name.slice(dot + 1).toLowerCase();
  const types: Readonly<Record<string, string>> = {
    html: 'text/html; charset=utf-8',
    htm: 'text/html; charset=utf-8',
    css: 'text/css; charset=utf-8',
    js: 'text/javascript; charset=utf-8',
    mjs: 'text/javascript; charset=utf-8',
    cjs: 'text/javascript; charset=utf-8',
    json: 'application/json; charset=utf-8',
    txt: 'text/plain; charset=utf-8',
    md: 'text/markdown; charset=utf-8',
    xml: 'application/xml; charset=utf-8',
    svg: 'image/svg+xml',
    png: 'image/png',
    jpg: 'image/jpeg',
    jpeg: 'image/jpeg',
    gif: 'image/gif',
    webp: 'image/webp',
    ico: 'image/x-icon',
    pdf: 'application/pdf',
    mp3: 'audio/mpeg',
    wav: 'audio/wav',
    ogg: 'audio/ogg',
    mp4: 'video/mp4',
    m4v: 'video/x-m4v',
    mkv: 'video/x-matroska',
    mka: 'audio/x-matroska',
    webm: 'video/webm',
    wasm: 'application/wasm',
    zip: 'application/zip',
  };
  return types[extension] ?? 'application/octet-stream';
}

function parseClientRange(header: string | undefined, size: number): ByteRange | null | 'invalid' {
  if (header === undefined) return null;
  if (!header.startsWith('bytes=')) return 'invalid';

  const specification = header.slice('bytes='.length).trim();
  if (specification.includes(',')) return 'invalid';
  const match = /^(\d*)-(\d*)$/.exec(specification);
  if (match === null || (match[1] === '' && match[2] === '')) return 'invalid';

  let start: number;
  let end: number;

  if (match[1] === '') {
    const suffixLength = Number(match[2]);
    if (!Number.isSafeInteger(suffixLength) || suffixLength <= 0 || size === 0) return 'invalid';
    start = Math.max(0, size - suffixLength);
    end = size - 1;
  } else {
    start = Number(match[1]);
    end = match[2] === '' ? size - 1 : Number(match[2]);
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end)) return 'invalid';
    if (start < 0 || start >= size || end < start) return 'invalid';
    end = Math.min(end, size - 1);
  }

  return { start, end };
}

async function responseToReadable(response: Response): Promise<Readable> {
  if (response.body === null) throw new Error('Remote response had no body.');
  return Readable.fromWeb(response.body as NodeReadableStream<Uint8Array>);
}

async function openRemoteRange(source: ZipSource, start: number, end: number): Promise<Readable> {
  const response = await requireRangeResponse(source, start, end);
  return responseToReadable(response);
}

function htmlEscape(value: string): string {
  return value.replace(/[&<>"']/g, (character) => {
    switch (character) {
      case '&': return '&amp;';
      case '<': return '&lt;';
      case '>': return '&gt;';
      case '"': return '&quot;';
      case "'": return '&#39;';
      default: return character;
    }
  });
}

function encodeArchivePath(name: string): string {
  return `/${name.split('/').map(encodeURIComponent).join('/')}`;
}

function directChildren(prefix: string, entries: ReadonlyMap<string, ZipEntry>): string[] {
  const children = new Set<string>();

  for (const name of entries.keys()) {
    if (!name.startsWith(prefix) || name === prefix) continue;
    const remainder = name.slice(prefix.length);
    const slash = remainder.indexOf('/');
    children.add(slash < 0 ? remainder : `${remainder.slice(0, slash)}/`);
  }

  return [...children].sort((left, right) => left.localeCompare(right));
}

function renderDirectory(archiveUrl: URL, prefix: string, entries: ReadonlyMap<string, ZipEntry>): string {
  const children = directChildren(prefix, entries);
  const title = prefix === '' ? '/' : `/${prefix}`;
  const parent = prefix === ''
    ? ''
    : `<li><a href="${encodeArchivePath(prefix.replace(/[^/]+\/$/, ''))}">../</a></li>`;
  const items = children.map((child) => {
    const fullName = `${prefix}${child}`;
    return `<li><a href="${encodeArchivePath(fullName)}">${htmlEscape(child)}</a></li>`;
  }).join('\n');

  return `<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>${htmlEscape(title)}</title>
<style>
body{font:16px/1.5 system-ui,sans-serif;max-width:70rem;margin:2rem auto;padding:0 1rem}ul{list-style:none;padding:0}li{padding:.15rem 0}a{text-decoration:none}a:hover{text-decoration:underline}code{overflow-wrap:anywhere}
</style>
</head>
<body>
<h1>${htmlEscape(title)}</h1>
<p>Remote ZIP: <code>${htmlEscape(archiveUrl.href)}</code></p>
<ul>${parent}${items}</ul>
</body>
</html>`;
}

function decodeRequestPath(request: IncomingMessage): string | null {
  let parsed: URL;
  try {
    parsed = new URL(request.url ?? '/', `http://${request.headers.host ?? 'localhost'}`);
  } catch {
    return null;
  }

  try {
    return parsed.pathname
      .slice(1)
      .split('/')
      .map((segment) => decodeURIComponent(segment))
      .join('/');
  } catch {
    return null;
  }
}

function sendText(response: ServerResponse, status: number, text: string): void {
  const body = Buffer.from(text, 'utf8');
  response.writeHead(status, {
    'Content-Type': 'text/plain; charset=utf-8',
    'Content-Length': body.length,
  });
  response.end(body);
}

function hasDirectory(prefix: string, entries: ReadonlyMap<string, ZipEntry>): boolean {
  for (const name of entries.keys()) {
    if (name.startsWith(prefix) && name !== prefix) return true;
  }
  return false;
}

async function serveStoredEntry(
  source: ZipSource,
  request: IncomingMessage,
  response: ServerResponse,
  entry: ZipEntry,
  dataOffset: number,
): Promise<void> {
  const parsedRange = parseClientRange(request.headers.range, entry.size);
  if (parsedRange === 'invalid') {
    response.writeHead(416, { 'Content-Range': `bytes */${entry.size}` });
    response.end();
    return;
  }

  const range = parsedRange ?? (entry.size === 0 ? null : { start: 0, end: entry.size - 1 });
  const headers: Record<string, string | number> = {
    'Content-Type': getContentType(entry.name),
    'Accept-Ranges': 'bytes',
  };

  if (entry.size === 0) {
    headers['Content-Length'] = 0;
    response.writeHead(200, headers);
    response.end();
    return;
  }

  if (range === null) throw new Error('Internal range error.');

  const length = range.end - range.start + 1;
  headers['Content-Length'] = length;
  if (parsedRange !== null) {
    headers['Content-Range'] = `bytes ${range.start}-${range.end}/${entry.size}`;
  }

  response.writeHead(parsedRange === null ? 200 : 206, headers);
  if (request.method === 'HEAD') {
    response.end();
    return;
  }

  const remote = await openRemoteRange(source, dataOffset + range.start, dataOffset + range.end);
  await pipeline(remote, response);
}

function getCachedDataOffset(source: ZipSource, entry: ZipEntry): Promise<number> {
  const existing = source.dataOffsetPromises.get(entry.name);
  if (existing !== undefined) return existing;
  const pending = getEntryDataOffset(source, entry);
  source.dataOffsetPromises.set(entry.name, pending);
  return pending;
}

async function readSome(upstream: Readable, maximumBytes?: number): Promise<Buffer | null> {
  for (;;) {
    let raw: unknown = null;
    if (maximumBytes === undefined) {
      raw = upstream.read() as unknown;
    } else if (upstream.readableLength > 0) {
      raw = upstream.read(Math.min(maximumBytes, upstream.readableLength)) as unknown;
    } else {
      upstream.read(0);
    }

    if (raw !== null) return toBuffer(raw);
    if (upstream.readableEnded) return null;
    if (upstream.destroyed) throw new Error('upstream stream was destroyed before EOF');

    const event = await waitForReadable(upstream);
    if (event === 'end') {
      const tail: unknown = upstream.read(maximumBytes) as unknown;
      return tail === null ? null : toBuffer(tail);
    }
  }
}

function toBuffer(value: unknown): Buffer {
  if (Buffer.isBuffer(value)) return value;
  if (value instanceof Uint8Array) {
    return Buffer.from(value.buffer, value.byteOffset, value.byteLength);
  }
  if (typeof value === 'string') return Buffer.from(value);
  throw new TypeError('upstream must be a byte stream');
}

function waitForReadable(upstream: Readable): Promise<'readable' | 'end'> {
  return new Promise((resolve, reject) => {
    const cleanup = (): void => {
      upstream.off('readable', onReadable);
      upstream.off('end', onEnd);
      upstream.off('error', onError);
      upstream.off('close', onClose);
    };
    const onReadable = (): void => {
      cleanup();
      resolve('readable');
    };
    const onEnd = (): void => {
      cleanup();
      resolve('end');
    };
    const onError = (error: Error): void => {
      cleanup();
      reject(error);
    };
    const onClose = (): void => {
      cleanup();
      if (upstream.readableEnded) resolve('end');
      else reject(new Error('upstream closed before EOF'));
    };

    upstream.once('readable', onReadable);
    upstream.once('end', onEnd);
    upstream.once('error', onError);
    upstream.once('close', onClose);
  });
}

function waitForDrainOrClose(downstream: ServerResponse): Promise<void> {
  if (!downstream.writableNeedDrain) return Promise.resolve();

  return new Promise((resolve, reject) => {
    const cleanup = (): void => {
      downstream.off('drain', onDrain);
      downstream.off('close', onClose);
      downstream.off('error', onError);
    };
    const onDrain = (): void => {
      cleanup();
      resolve();
    };
    const onClose = (): void => {
      cleanup();
      reject(new ConsumerClosedError());
    };
    const onError = (error: Error): void => {
      cleanup();
      reject(error);
    };

    downstream.once('drain', onDrain);
    downstream.once('close', onClose);
    downstream.once('error', onError);
  });
}

async function serveDeflatedEntry(
  source: ZipSource,
  request: IncomingMessage,
  response: ServerResponse,
  entry: ZipEntry,
  dataOffset: number,
): Promise<void> {
  response.statusCode = 200;
  response.setHeader('Content-Type', getContentType(entry.name));
  response.setHeader('Accept-Ranges', 'none');
  response.setHeader('Cache-Control', 'no-store');
  response.setHeader('X-Accel-Buffering', 'no');

  // Intentionally omit Content-Length and ignore Range. A known length or a
  // 206 response makes libavformat/mpv treat the resource as seekable. A ZIP
  // DEFLATE stream cannot seek without replaying from byte zero, so expose it
  // as a true chunked one-way stream instead.
  if (request.method === 'HEAD' || entry.size === 0) {
    response.end();
    return;
  }

  request.socket.setKeepAlive(true, 1_000);

  const compressedEnd = dataOffset + entry.compressedSize - 1;
  const remote = await openRemoteRange(source, dataOffset, compressedEnd);
  const inflate = createInflateRaw();
  const onRemoteError = (error: Error): void => {
    inflate.destroy(error);
  };
  remote.once('error', onRemoteError);
  remote.pipe(inflate);

  try {
    await bridgeNonSeekableStream(inflate, response);
  } catch (error: unknown) {
    if (error instanceof ConsumerClosedError) return;
    throw error;
  } finally {
    remote.off('error', onRemoteError);
    remote.destroy();
    inflate.destroy();
  }
}

async function serveEntry(
  source: ZipSource,
  request: IncomingMessage,
  response: ServerResponse,
  entry: ZipEntry,
): Promise<void> {
  if ((entry.flags & 0x0001) !== 0) {
    sendText(response, 501, 'Encrypted ZIP entries are not supported.\n');
    return;
  }

  if (entry.method !== 0 && entry.method !== 8) {
    sendText(response, 501, `ZIP compression method ${entry.method} is not supported.\n`);
    return;
  }

  const dataOffset = await getCachedDataOffset(source, entry);
  if (entry.method === 0) {
    await serveStoredEntry(source, request, response, entry, dataOffset);
  } else {
    await serveDeflatedEntry(source, request, response, entry, dataOffset);
  }
}

async function handleRequest(
  source: ZipSource,
  request: IncomingMessage,
  response: ServerResponse,
  index: ZipIndex,
): Promise<void> {
  if (request.method !== 'GET' && request.method !== 'HEAD') {
    response.writeHead(405, { Allow: 'GET, HEAD' });
    response.end();
    return;
  }

  const path = decodeRequestPath(request);
  if (path === null) {
    sendText(response, 400, 'Invalid URL path.\n');
    return;
  }

  const entry = index.entries.get(path);
  if (entry !== undefined && !entry.directory) {
    await serveEntry(source, request, response, entry);
    return;
  }

  const prefix = path === '' ? '' : path.endsWith('/') ? path : `${path}/`;
  const explicitDirectory = index.entries.get(prefix)?.directory === true;
  if (explicitDirectory || hasDirectory(prefix, index.entries)) {
    if (path !== '' && !path.endsWith('/')) {
      response.writeHead(308, { Location: `${encodeArchivePath(prefix)}` });
      response.end();
      return;
    }

    const html = renderDirectory(source.archiveUrl, prefix, index.entries);
    const body = Buffer.from(html, 'utf8');
    response.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Content-Length': body.length,
    });
    if (request.method === 'HEAD') response.end();
    else response.end(body);
    return;
  }

  sendText(response, 404, 'Not found in ZIP.\n');
}

interface StreamingEntryState {
  readonly name: string;
  readonly method: number;
  readonly flags: number;
  readonly cachePath: string;
  readonly waiters: Set<() => void>;
  available: number;
  complete: boolean;
  error: Error | null;
}

class StreamCursor {
  private buffered = Buffer.alloc(0);
  private readonly stream: Readable;

  constructor(stream: Readable) {
    this.stream = stream;
    stream.pause();
  }

  unread(chunk: Buffer): void {
    if (chunk.length === 0) return;
    this.buffered = this.buffered.length === 0 ? chunk : Buffer.concat([chunk, this.buffered]);
  }

  async readExact(length: number): Promise<Buffer> {
    if (length === 0) return Buffer.alloc(0);
    const chunks: Buffer[] = [];
    let total = 0;
    while (total < length) {
      const chunk = await this.readChunk(length - total);
      if (chunk === null) throw new Error(`Unexpected end of ZIP stream while reading ${length} bytes.`);
      chunks.push(chunk);
      total += chunk.length;
    }
    return chunks.length === 1 ? chunks[0]! : Buffer.concat(chunks, total);
  }

  async readChunk(maximumBytes = 64 * 1024): Promise<Buffer | null> {
    if (this.buffered.length > 0) {
      const length = Math.min(maximumBytes, this.buffered.length);
      const chunk = this.buffered.subarray(0, length);
      this.buffered = this.buffered.subarray(length);
      return chunk;
    }
    const chunk = await readSome(this.stream, maximumBytes);
    if (chunk === null || chunk.length <= maximumBytes) return chunk;
    this.buffered = chunk.subarray(maximumBytes);
    return chunk.subarray(0, maximumBytes);
  }
}

function wakeStreamingEntry(entry: StreamingEntryState): void {
  for (const resolve of entry.waiters) resolve();
  entry.waiters.clear();
}

function waitForStreamingEntry(entry: StreamingEntryState, response?: ServerResponse): Promise<void> {
  if (entry.complete || entry.error !== null) return Promise.resolve();
  return new Promise<void>((resolve, reject) => {
    let settled = false;
    const cleanup = (): void => {
      entry.waiters.delete(onReady);
      response?.off('close', onClose);
      response?.off('error', onError);
    };
    const finish = (error?: Error): void => {
      if (settled) return;
      settled = true;
      cleanup();
      if (error === undefined) resolve();
      else reject(error);
    };
    const onReady = (): void => finish();
    const onClose = (): void => finish();
    const onError = (error: Error): void => finish(error);
    entry.waiters.add(onReady);
    response?.once('close', onClose);
    response?.once('error', onError);
  });
}

async function writeChunk(output: NodeJS.WritableStream, chunk: Buffer): Promise<void> {
  if (chunk.length === 0) return;
  await new Promise<void>((resolve, reject) => {
    output.write(chunk, (error?: Error | null) => error === undefined || error === null ? resolve() : reject(error));
  });
}

async function closeWritable(output: NodeJS.WritableStream): Promise<void> {
  await new Promise<void>((resolve, reject) => {
    output.once('error', reject);
    output.end(() => resolve());
  });
}

async function cacheStoredKnown(
  cursor: StreamCursor,
  entry: StreamingEntryState,
  compressedSize: number,
): Promise<void> {
  const output = createWriteStream(entry.cachePath, { flags: 'w' });
  try {
    let remaining = compressedSize;
    while (remaining > 0) {
      const chunk = await cursor.readExact(Math.min(64 * 1024, remaining));
      await writeChunk(output, chunk);
      remaining -= chunk.length;
      entry.available += chunk.length;
      wakeStreamingEntry(entry);
    }
    await closeWritable(output);
  } catch (error: unknown) {
    output.destroy();
    throw error;
  }
}

async function cacheDeflatedKnown(
  cursor: StreamCursor,
  entry: StreamingEntryState,
  compressedSize: number,
): Promise<void> {
  const output = createWriteStream(entry.cachePath, { flags: 'w' });
  const inflate = createInflateRaw();
  inflate.on('data', (chunk: Buffer) => {
    entry.available += chunk.length;
    wakeStreamingEntry(entry);
  });
  const piping = pipeline(inflate, output);
  try {
    let remaining = compressedSize;
    while (remaining > 0) {
      const chunk = await cursor.readExact(Math.min(64 * 1024, remaining));
      await writeChunk(inflate, chunk);
      remaining -= chunk.length;
    }
    inflate.end();
    await piping;
  } catch (error: unknown) {
    inflate.destroy();
    output.destroy();
    throw error;
  }
}

async function cacheDeflatedUnknown(
  cursor: StreamCursor,
  entry: StreamingEntryState,
): Promise<number> {
  const output = createWriteStream(entry.cachePath, { flags: 'w' });
  const inflate = createInflateRaw();
  inflate.on('data', (chunk: Buffer) => {
    entry.available += chunk.length;
    wakeStreamingEntry(entry);
  });
  const piping = pipeline(inflate, output);
  let compressedSize = 0;

  try {
    while (!inflate.readableEnded) {
      const chunk = await cursor.readChunk();
      if (chunk === null) throw new Error(`Unexpected end of ZIP stream inside ${JSON.stringify(entry.name)}.`);
      const before = inflate.bytesWritten;
      await writeChunk(inflate, chunk);
      const consumed = inflate.bytesWritten - before;
      if (consumed < 0 || consumed > chunk.length) {
        throw new Error(`Invalid DEFLATE byte count while reading ${JSON.stringify(entry.name)}.`);
      }
      compressedSize += consumed;
      if (consumed < chunk.length) cursor.unread(chunk.subarray(consumed));
    }
    inflate.end();
    await piping;
    return compressedSize;
  } catch (error: unknown) {
    inflate.destroy();
    output.destroy();
    throw error;
  }
}

async function consumeDataDescriptor(
  cursor: StreamCursor,
  zip64: boolean,
  actualCompressedSize: number,
  actualSize: number,
): Promise<void> {
  const first = await cursor.readExact(4);
  const hasSignature = readU32(first, 0) === DATA_DESCRIPTOR_SIGNATURE;
  if (hasSignature) await cursor.readExact(4); // CRC32; validation is not needed for framing.
  // Without the optional signature, the first four bytes already were CRC32.
  const sizes = await cursor.readExact(zip64 ? 16 : 8);
  const compressedSize = zip64 ? readU64(sizes, 0) : readU32(sizes, 0);
  const size = zip64 ? readU64(sizes, 8) : readU32(sizes, 4);
  if (compressedSize !== actualCompressedSize || size !== actualSize) {
    throw new Error(
      `ZIP data descriptor size mismatch: expected ${actualCompressedSize}/${actualSize}, got ${compressedSize}/${size}.`,
    );
  }
}

async function parseStreamingZip(
  stream: Readable,
  cacheDir: string,
  entries: Map<string, StreamingEntryState>,
  publish: (entry: StreamingEntryState) => void,
): Promise<void> {
  const cursor = new StreamCursor(stream);
  let entryIndex = 0;

  while (true) {
    const firstSignatureBytes = await cursor.readChunk(4);
    if (firstSignatureBytes === null) return;
    const signatureBytes = firstSignatureBytes.length === 4
      ? firstSignatureBytes
      : Buffer.concat([firstSignatureBytes, await cursor.readExact(4 - firstSignatureBytes.length)], 4);
    const signature = readU32(signatureBytes, 0);
    if (signature === CENTRAL_SIGNATURE || signature === EOCD_SIGNATURE || signature === ZIP64_EOCD_SIGNATURE) return;
    if (signature !== LOCAL_SIGNATURE) {
      throw new Error(`Unexpected ZIP record signature 0x${signature.toString(16).padStart(8, '0')}.`);
    }

    const fixed = await cursor.readExact(26);
    const flags = readU16(fixed, 2);
    const method = readU16(fixed, 4);
    let compressedSize = readU32(fixed, 14);
    let size = readU32(fixed, 18);
    const nameLength = readU16(fixed, 22);
    const extraLength = readU16(fixed, 24);
    const nameBytes = await cursor.readExact(nameLength);
    const extra = await cursor.readExact(extraLength);
    const name = decodeZipName(nameBytes, (flags & 0x0800) !== 0);
    const directory = name.endsWith('/');
    const zip64Header = compressedSize === 0xffffffff || size === 0xffffffff;
    const zip64 = parseZip64Extra(extra, size === 0xffffffff, compressedSize === 0xffffffff, false);
    if (size === 0xffffffff) size = zip64.size ?? Number.NaN;
    if (compressedSize === 0xffffffff) compressedSize = zip64.compressedSize ?? Number.NaN;

    if ((flags & 0x0001) !== 0) throw new Error(`Encrypted ZIP entry ${JSON.stringify(name)} is not supported.`);
    if (method !== 0 && method !== 8) {
      throw new Error(`ZIP compression method ${method} for ${JSON.stringify(name)} is not supported.`);
    }

    const hasDescriptor = (flags & 0x0008) !== 0;
    const headerHasKnownSize = Number.isSafeInteger(compressedSize) && compressedSize >= 0 && (!hasDescriptor || compressedSize !== 0);
    if (!directory && method === 0 && hasDescriptor && !headerHasKnownSize) {
      throw new Error(
        `Stored entry ${JSON.stringify(name)} has an unknown-size data descriptor; this cannot be parsed unambiguously from a one-way ZIP stream.`,
      );
    }

    if (directory) {
      if (headerHasKnownSize && compressedSize > 0) await cursor.readExact(compressedSize);
      if (hasDescriptor) {
        if (!headerHasKnownSize) {
          compressedSize = 0;
          size = 0;
        }
        await consumeDataDescriptor(cursor, zip64Header, compressedSize, size);
      }
      continue;
    }

    const cachePath = join(cacheDir, `${String(entryIndex).padStart(8, '0')}.bin`);
    entryIndex += 1;
    await writeFile(cachePath, Buffer.alloc(0));
    const entry: StreamingEntryState = {
      name,
      method,
      flags,
      cachePath,
      waiters: new Set<() => void>(),
      available: 0,
      complete: false,
      error: null,
    };
    entries.set(name, entry);
    publish(entry);

    try {
      let actualCompressedSize: number;
      if (method === 0) {
        actualCompressedSize = compressedSize;
        await cacheStoredKnown(cursor, entry, compressedSize);
      } else if (headerHasKnownSize) {
        actualCompressedSize = compressedSize;
        await cacheDeflatedKnown(cursor, entry, compressedSize);
      } else {
        actualCompressedSize = await cacheDeflatedUnknown(cursor, entry);
      }

      if (hasDescriptor) {
        await consumeDataDescriptor(cursor, zip64Header, actualCompressedSize, entry.available);
      } else if (Number.isSafeInteger(size) && size !== entry.available) {
        throw new Error(
          `Uncompressed size mismatch for ${JSON.stringify(name)}: expected ${size}, got ${entry.available}.`,
        );
      }
      entry.complete = true;
      wakeStreamingEntry(entry);
    } catch (error: unknown) {
      entry.error = error instanceof Error ? error : new Error(String(error));
      wakeStreamingEntry(entry);
      throw error;
    }
  }
}

function parseStreamingRange(value: string | undefined, size: number): ByteRange | 'invalid' | null {
  return parseClientRange(value, size);
}

async function serveCompletedStreamingEntry(
  entry: StreamingEntryState,
  request: IncomingMessage,
  response: ServerResponse,
): Promise<void> {
  const range = parseStreamingRange(request.headers.range, entry.available);
  if (range === 'invalid') {
    response.writeHead(416, { 'Content-Range': `bytes */${entry.available}`, 'Accept-Ranges': 'bytes' });
    response.end();
    return;
  }
  const selected = range ?? (entry.available === 0 ? null : { start: 0, end: entry.available - 1 });
  const headers: Record<string, string | number> = {
    'Content-Type': getContentType(entry.name),
    'Accept-Ranges': 'bytes',
    'Content-Length': selected === null ? 0 : selected.end - selected.start + 1,
  };
  if (range !== null) headers['Content-Range'] = `bytes ${range.start}-${range.end}/${entry.available}`;
  response.writeHead(range === null ? 200 : 206, headers);
  if (request.method === 'HEAD' || selected === null) {
    response.end();
    return;
  }
  await pipeline(createReadStream(entry.cachePath, { start: selected.start, end: selected.end }), response);
}

async function serveGrowingStreamingEntry(
  entry: StreamingEntryState,
  request: IncomingMessage,
  response: ServerResponse,
): Promise<void> {
  response.statusCode = 200;
  response.setHeader('Content-Type', getContentType(entry.name));
  response.setHeader('Accept-Ranges', 'none');
  response.setHeader('Cache-Control', 'no-store');
  response.setHeader('X-Accel-Buffering', 'no');
  if (request.method === 'HEAD') {
    response.end();
    return;
  }

  request.socket.setKeepAlive(true, 1_000);
  const handle = await open(entry.cachePath, 'r');
  let offset = 0;
  try {
    while (!response.destroyed) {
      if (entry.error !== null) throw entry.error;
      if (offset < entry.available) {
        const length = Math.min(64 * 1024, entry.available - offset);
        const buffer = Buffer.allocUnsafe(length);
        const { bytesRead } = await handle.read(buffer, 0, length, offset);
        if (bytesRead === 0) {
          await waitForStreamingEntry(entry, response);
          continue;
        }
        offset += bytesRead;
        if (!response.write(buffer.subarray(0, bytesRead))) await waitForDrainOrClose(response);
        continue;
      }
      if (entry.complete) break;
      await waitForStreamingEntry(entry, response);
    }
    if (!response.destroyed && !response.writableEnded) response.end();
  } finally {
    await handle.close();
  }
}

async function handleStreamingZipRequest(
  request: IncomingMessage,
  response: ServerResponse,
  label: string,
  entries: ReadonlyMap<string, StreamingEntryState>,
): Promise<void> {
  if (request.method !== 'GET' && request.method !== 'HEAD') {
    response.writeHead(405, { Allow: 'GET, HEAD' });
    response.end();
    return;
  }
  const path = decodeRequestPath(request);
  if (path === null) {
    sendText(response, 400, 'Invalid URL path.\n');
    return;
  }
  const entry = entries.get(path);
  if (entry !== undefined) {
    if (entry.error !== null) {
      sendText(response, 502, `Archive entry failed: ${entry.error.message}\n`);
      return;
    }
    if (entry.complete) await serveCompletedStreamingEntry(entry, request, response);
    else await serveGrowingStreamingEntry(entry, request, response);
    return;
  }

  const prefix = path === '' ? '' : path.endsWith('/') ? path : `${path}/`;
  const hasStreamingDirectory = [...entries.keys()].some((name) => name.startsWith(prefix) && name !== prefix);
  if (path === '' || hasStreamingDirectory) {
    const names = [...entries.keys()].filter((name) => name.startsWith(prefix));
    const body = Buffer.from(
      `${label}\n${names.map((name) => `${encodeArchivePath(name)}\n`).join('')}`,
      'utf8',
    );
    response.writeHead(200, { 'Content-Type': 'text/plain; charset=utf-8', 'Content-Length': body.length, 'Cache-Control': 'no-store' });
    if (request.method === 'HEAD') response.end();
    else response.end(body);
    return;
  }
  sendText(response, 404, 'Not discovered in archive yet.\n');
}

export async function startStreamingZipServer(
  options: StreamingZipServerOptions,
): Promise<RunningStreamingZipServer> {
  const host = options.host ?? '127.0.0.1';
  const port = options.port ?? 0;
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error(`Invalid port: ${port}`);

  const cacheDir = await mkdtemp(join(tmpdir(), 'restream-streaming-zip-'));
  const entries = new Map<string, StreamingEntryState>();
  const files: StreamingZipServedFile[] = [];
  let baseUrl = '';

  const server = createServer((request, response) => {
    void handleStreamingZipRequest(request, response, options.label ?? 'Streaming ZIP', entries).catch((error: unknown) => {
      const message = error instanceof Error ? error.message : String(error);
      if (!response.headersSent) sendText(response, 502, `Streaming error: ${message}\n`);
      else if (!response.destroyed) response.destroy(error instanceof Error ? error : new Error(message));
    });
  });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.once('listening', resolve);
    server.listen(port, host);
  });
  const address = server.address();
  if (address === null || typeof address === 'string') {
    server.close();
    await rm(cacheDir, { recursive: true, force: true });
    throw new Error('HTTP server did not expose a TCP listening address.');
  }
  const printableHost = address.address.includes(':') ? `[${address.address}]` : address.address;
  baseUrl = `http://${printableHost}:${address.port}`;

  const publish = (entry: StreamingEntryState): void => {
    const file: StreamingZipServedFile = {
      get name() { return entry.name; },
      get url() { return `${baseUrl}${encodeArchivePath(entry.name)}`; },
      get method() { return entry.method; },
      get size() { return entry.complete ? entry.available : null; },
      get complete() { return entry.complete; },
    };
    files.push(file);
    options.onEntry?.(file);
  };

  const done = parseStreamingZip(options.stream, cacheDir, entries, publish).catch((error: unknown) => {
    for (const entry of entries.values()) {
      if (!entry.complete && entry.error === null) {
        entry.error = error instanceof Error ? error : new Error(String(error));
        wakeStreamingEntry(entry);
      }
    }
    throw error;
  });

  server.once('close', () => {
    options.stream.destroy();
    void done.catch(() => undefined).finally(() => rm(cacheDir, { recursive: true, force: true }));
  });

  const stats: ZipServerStats = {
    get backend() { return 'streaming' as const; },
    get archiveSize() { return null; },
    get cacheBytes() {
      let total = 0;
      for (const entry of entries.values()) total += entry.available;
      return total;
    },
    get entryCount() { return entries.size; },
    get completedEntries() {
      let total = 0;
      for (const entry of entries.values()) if (entry.complete) total += 1;
      return total;
    },
    get growingEntries() {
      let total = 0;
      for (const entry of entries.values()) if (!entry.complete && entry.error === null) total += 1;
      return total;
    },
    get cacheDirectory() { return cacheDir; },
  };

  return { server, baseUrl, files, done, stats };
}

function parseZipCli(argv: readonly string[]): ZipServerOptions {
  const archiveUrlText = argv[0];
  const portText = argv[1] ?? process.env.PORT ?? '0';
  const host = process.env.HOST ?? '127.0.0.1';

  if (archiveUrlText === undefined || argv.length > 2) {
    throw new Error(`Usage: bun ${process.argv[1]} <archive-url> [port]`);
  }

  let archiveUrl: URL;
  try {
    archiveUrl = new URL(archiveUrlText);
  } catch {
    throw new Error(`Invalid URL: ${archiveUrlText}`);
  }

  const port = Number(portText);
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new Error(`Invalid port: ${portText}`);
  }

  return { archiveUrl, host, port };
}

export async function startZipServer(options: ZipServerOptions): Promise<RunningZipServer> {
  if (options.archiveUrl.protocol !== 'http:' && options.archiveUrl.protocol !== 'https:') {
    throw new Error('The ZIP URL must use HTTP or HTTPS.');
  }

  const host = options.host ?? '127.0.0.1';
  const port = options.port ?? 0;
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new Error(`Invalid port: ${port}`);
  }

  const source: ZipSource = {
    archiveUrl: options.archiveUrl,
    dataOffsetPromises: new Map<string, Promise<number>>(),
  };
  const index = await buildZipIndex(source);

  const server = createServer((request, response) => {
    void handleRequest(source, request, response, index).catch((error: unknown) => {
      const message = error instanceof Error ? error.message : String(error);
      console.error(`${request.method ?? '?'} ${request.url ?? '/'}: ${message}`);
      if (!response.headersSent) sendText(response, 502, `Streaming error: ${message}\n`);
      else response.destroy(error instanceof Error ? error : new Error(message));
    });
  });

  await new Promise<void>((resolve, reject) => {
    const onError = (error: Error): void => {
      server.off('listening', onListening);
      reject(error);
    };
    const onListening = (): void => {
      server.off('error', onError);
      resolve();
    };

    server.once('error', onError);
    server.once('listening', onListening);
    server.listen(port, host);
  });

  const address = server.address();
  if (address === null || typeof address === 'string') {
    server.close();
    throw new Error('HTTP server did not expose a TCP listening address.');
  }

  const printableHost = address.address.includes(':') ? `[${address.address}]` : address.address;
  const baseUrl = `http://${printableHost}:${address.port}`;
  const files = [...index.entries.values()]
    .filter((entry) => !entry.directory)
    .sort((left, right) => left.name.localeCompare(right.name))
    .map((entry): ZipServedFile => ({
      name: entry.name,
      url: `${baseUrl}${encodeArchivePath(entry.name)}`,
      method: entry.method,
      size: entry.size,
    }));

  const stats: ZipServerStats = {
    backend: 'indexed',
    archiveSize: index.archiveSize,
    cacheBytes: 0,
    entryCount: index.entries.size,
    completedEntries: index.entries.size,
    growingEntries: 0,
    cacheDirectory: null,
  };
  return { server, baseUrl, files, entryCount: index.entries.size, archiveSize: index.archiveSize, stats };
}

async function openSequentialZipUrl(archiveUrl: URL): Promise<Readable> {
  const response = await fetch(archiveUrl, {
    redirect: 'follow',
    headers: { 'Accept-Encoding': 'identity' },
  });
  if (!response.ok || response.body === null) {
    await response.body?.cancel();
    throw new Error(`Remote ZIP returned HTTP ${response.status}.`);
  }
  const encoding = response.headers.get('content-encoding');
  if (encoding !== null && encoding.toLowerCase() !== 'identity') {
    await response.body.cancel();
    throw new Error(`Remote server applied Content-Encoding ${encoding}; ZIP framing would be invalid.`);
  }
  return Readable.fromWeb(response.body as NodeReadableStream<Uint8Array>);
}

export type ArchiveKind = 'zip' | 'rar' | '7z' | 'tar';

export function archiveKind(name: string): ArchiveKind | null {
  const lower = name.toLowerCase().split(/[?#]/, 1)[0] ?? '';
  if (lower.endsWith('.zip')) return 'zip';
  if (/\.(?:part\d+\.)?rar$/.test(lower)) return 'rar';
  if (lower.endsWith('.7z')) return '7z';
  if (/\.(?:tar|tar\.gz|tgz|tar\.xz|txz|tar\.bz2|tbz2)$/.test(lower)) return 'tar';
  return null;
}

function safeName(raw: string): string {
  return basename(raw.replaceAll('\\', '/')) || 'archive';
}

function safeArchiveName(options: ZipServerOptions): string {
  const supplied = options.archiveName?.trim();
  const raw = supplied === undefined || supplied === null || supplied === ''
    ? decodeURIComponent(options.archiveUrl.pathname.split('/').at(-1) ?? 'archive')
    : supplied;
  return safeName(raw);
}

async function downloadArchive(archiveUrl: URL, target: string): Promise<number> {
  const response = await fetch(archiveUrl, { redirect: 'follow', headers: { 'Accept-Encoding': 'identity' } });
  if (!response.ok || response.body === null) {
    await response.body?.cancel();
    throw new Error(`Remote archive returned HTTP ${response.status}.`);
  }
  const encoding = response.headers.get('content-encoding');
  if (encoding !== null && encoding.toLowerCase() !== 'identity') {
    await response.body.cancel();
    throw new Error(`Remote server applied Content-Encoding ${encoding}; archive bytes would be altered.`);
  }
  await pipeline(Readable.fromWeb(response.body as NodeReadableStream<Uint8Array>), createWriteStream(target, { flags: 'wx' }));
  return (await stat(target)).size;
}

async function runArchiveTool(command: string, args: readonly string[]): Promise<void> {
  const child = spawn(command, [...args], { stdio: ['ignore', 'ignore', 'pipe'] });
  const chunks: Buffer[] = [];
  let captured = 0;
  child.stderr.on('data', (chunk: Buffer) => {
    if (captured >= 64 * 1024) return;
    const kept = chunk.subarray(0, 64 * 1024 - captured);
    chunks.push(kept);
    captured += kept.length;
  });
  const code = await new Promise<number | null>((resolve, reject) => {
    child.once('error', reject);
    child.once('exit', resolve);
  });
  if (code !== 0) {
    const detail = Buffer.concat(chunks).toString('utf8').trim();
    throw new Error(`${command} exited with status ${code}${detail === '' ? '' : `: ${detail}`}`);
  }
}

async function extractedFiles(root: string): Promise<Array<{ readonly name: string; readonly path: string; readonly size: number }>> {
  const files: Array<{ name: string; path: string; size: number }> = [];
  const visit = async (directory: string): Promise<void> => {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const path = join(directory, entry.name);
      if (entry.isSymbolicLink()) continue;
      if (entry.isDirectory()) await visit(path);
      else if (entry.isFile()) {
        const info = await stat(path);
        const name = relative(root, path).split(sep).join('/');
        if (name !== '' && !name.startsWith('../')) files.push({ name, path, size: info.size });
      }
    }
  };
  await visit(root);
  return files.sort((left, right) => left.name.localeCompare(right.name));
}

async function startExtractedArchiveServer(options: ZipServerOptions): Promise<RunningAutoZipServer> {
  const host = options.host ?? '127.0.0.1';
  const port = options.port ?? 0;
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error(`Invalid port: ${port}`);
  const cacheDir = await mkdtemp(join(tmpdir(), 'restream-extracted-archive-'));
  const inputDir = join(cacheDir, 'input');
  const outputDir = join(cacheDir, 'files');
  await mkdir(inputDir);
  await mkdir(outputDir);
  const name = safeArchiveName(options);
  const archivePath = join(inputDir, name);
  let server: Server | null = null;
  try {
    let archiveSize = await downloadArchive(options.archiveUrl, archivePath);
    for (const companion of options.companionArchives ?? []) {
      const companionName = safeName(companion.archiveName);
      const companionPath = join(inputDir, companionName);
      archiveSize += await downloadArchive(companion.archiveUrl, companionPath);
      if (/\.rar\.zip$/i.test(companionName)) {
        await runArchiveTool('bsdtar', ['--no-same-owner', '--no-same-permissions', '-xf', companionPath, '-C', inputDir]);
      }
    }
    await runArchiveTool('bsdtar', ['--no-same-owner', '--no-same-permissions', '-xf', archivePath, '-C', outputDir]);
    const extracted = await extractedFiles(outputDir);
    if (extracted.length === 0) throw new Error(`${name} contained no regular files`);
    const entries = new Map<string, StreamingEntryState>();
    for (const file of extracted) {
      entries.set(file.name, {
        name: file.name,
        method: -1,
        flags: 0,
        cachePath: file.path,
        waiters: new Set(),
        available: file.size,
        complete: true,
        error: null,
      });
    }
    server = createServer((request, response) => {
      void handleStreamingZipRequest(request, response, `Extracted ${name}`, entries).catch((error: unknown) => {
        const message = error instanceof Error ? error.message : String(error);
        if (!response.headersSent) sendText(response, 502, `Archive serving error: ${message}\n`);
        else response.destroy(error instanceof Error ? error : new Error(message));
      });
    });
    await new Promise<void>((resolve, reject) => {
      server!.once('error', reject);
      server!.once('listening', resolve);
      server!.listen(port, host);
    });
    const address = server.address();
    if (address === null || typeof address === 'string') throw new Error('HTTP server did not expose a TCP listening address.');
    const printableHost = address.address.includes(':') ? `[${address.address}]` : address.address;
    const baseUrl = `http://${printableHost}:${address.port}`;
    const files: StreamingZipServedFile[] = extracted.map((file) => ({
      name: file.name,
      url: `${baseUrl}${encodeArchivePath(file.name)}`,
      method: -1,
      size: file.size,
      complete: true,
    }));
    const extractedBytes = extracted.reduce((total, file) => total + file.size, 0);
    const stats: ZipServerStats = {
      backend: 'extracted',
      archiveSize,
      cacheBytes: extractedBytes,
      entryCount: files.length,
      completedEntries: files.length,
      growingEntries: 0,
      cacheDirectory: cacheDir,
    };
    server.once('close', () => { void rm(cacheDir, { recursive: true, force: true }); });
    return { server, baseUrl, files, streaming: false, entryCount: files.length, archiveSize, done: Promise.resolve(), stats };
  } catch (error) {
    server?.close();
    await rm(cacheDir, { recursive: true, force: true });
    throw error;
  }
}

export async function startAutoZipServer(options: ZipServerOptions): Promise<RunningAutoZipServer> {
  const kind = archiveKind(safeArchiveName(options));
  if (kind !== null && kind !== 'zip') return await startExtractedArchiveServer(options);
  try {
    const indexed = await startZipServer(options);
    const files: StreamingZipServedFile[] = indexed.files.map((file) => ({
      name: file.name,
      url: file.url,
      method: file.method,
      size: file.size,
      complete: true,
    }));
    return {
      server: indexed.server,
      baseUrl: indexed.baseUrl,
      files,
      streaming: false,
      entryCount: indexed.entryCount,
      archiveSize: indexed.archiveSize,
      done: Promise.resolve(),
      stats: indexed.stats,
    };
  } catch (rangeError: unknown) {
    const stream = await openSequentialZipUrl(options.archiveUrl);
    try {
      const streaming = await startStreamingZipServer({
        stream,
        label: options.archiveUrl.href,
        host: options.host,
        port: options.port,
      });
      return {
        server: streaming.server,
        baseUrl: streaming.baseUrl,
        files: streaming.files,
        streaming: true,
        entryCount: null,
        archiveSize: null,
        done: streaming.done,
        stats: streaming.stats,
      };
    } catch (streamError: unknown) {
      stream.destroy();
      const first = rangeError instanceof Error ? rangeError.message : String(rangeError);
      const second = streamError instanceof Error ? streamError.message : String(streamError);
      throw new Error(`ZIP range indexing failed (${first}); sequential fallback also failed (${second}).`);
    }
  }
}

async function main(): Promise<void> {
  const options = parseZipCli(process.argv.slice(2));
  console.log(`Indexing ${options.archiveUrl.href}`);
  const running = await startAutoZipServer(options);
  if (running.stats.backend === 'extracted') {
    console.log(`Extracted ${running.files.length} archive file${running.files.length === 1 ? '' : 's'} to temporary disk cache.`);
  } else if (running.streaming) {
    console.log('HTTP range indexing unavailable; scanning ZIP sequentially from the one-way source.');
    await running.done;
    console.log(`Discovered ${running.files.length} ZIP file${running.files.length === 1 ? '' : 's'}.`);
  } else {
    console.log(`Found ${running.entryCount ?? 0} ZIP entries (${(running.archiveSize ?? 0).toLocaleString()} remote bytes).`);
  }
  console.log(`Serving archive at ${running.baseUrl}/`);

  if (running.files.length > 0) {
    console.log('Files:');
    for (const file of running.files) {
      const method = file.method === 0 ? 'stored' : file.method === 8 ? 'deflated' : file.method === -1 ? 'extracted' : `method ${file.method}`;
      console.log(`  ${file.url}  (${method}, ${(file.size ?? 0).toLocaleString()} bytes)`);
    }
    if (running.files.some((file) => file.method === 8)) {
      console.log('Deflated entries are exposed as non-seekable chunked streams with a 1 KiB/s keepalive trickle under backpressure.');
    }
  }

  const shutdown = (): void => {
    running.server.close();
    process.exit(0);
  };
  process.once('SIGINT', shutdown);
  process.once('SIGTERM', shutdown);
}

const isMain = process.argv[1] !== undefined && fileURLToPath(import.meta.url) === process.argv[1];
if (isMain) {
  main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.stack ?? error.message : String(error));
    process.exit(1);
  });
}
