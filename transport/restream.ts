#!/usr/bin/env bun

import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { mkdtemp, open, rm, type FileHandle } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { performance } from "node:perf_hooks";
import { Readable } from "node:stream";
import type { ReadableStream as NodeReadableStream } from "node:stream/web";
import { fileURLToPath } from "node:url";

export interface BridgeOptions {
  /** Bytes per second to keep pulling while the downstream is backpressured. */
  idleBytesPerSecond?: number;
  /** How often idle-mode reads are paced. Lower values are smoother. */
  idleTickMs?: number;
  /** Largest upstream chunk kept in RAM by the bridge. */
  readChunkBytes?: number;
  /** Treat the HTTP response as backpressured above this queued byte count. */
  maxDownstreamBufferBytes?: number;
  /** Optional status callback for observability. */
  onStateChange?: (state: BridgeState) => void;
}

export interface BridgeState {
  mode: "full-speed" | "trickle";
  queuedBytes: number;
  peakQueuedBytes: number;
  downstreamBufferedBytes: number;
  totalUpstreamBytes: number;
  totalDownstreamBytes: number;
  upstreamBytesPerSecond: number;
  downstreamBytesPerSecond: number;
}

export class ConsumerClosedError extends Error {
  constructor() {
    super("downstream consumer closed");
    this.name = "ConsumerClosedError";
  }
}

/**
 * Bridges a one-way byte stream to an HTTP response.
 *
 * Normal mode pulls as fast as possible. Once the HTTP response is
 * backpressured, upstream intake is reduced to idleBytesPerSecond instead of
 * stopping. Trickled bytes spill to a temporary file rather than accumulating
 * without bound in RAM.
 */
export async function bridgeNonSeekableStream(
  upstream: Readable,
  downstream: ServerResponse,
  options: BridgeOptions = {},
): Promise<void> {
  const idleBytesPerSecond = options.idleBytesPerSecond ?? 1024;
  const idleTickMs = options.idleTickMs ?? 250;
  const readChunkBytes = options.readChunkBytes ?? 64 * 1024;
  const maxDownstreamBufferBytes = options.maxDownstreamBufferBytes ?? 256 * 1024;

  if (!Number.isFinite(idleBytesPerSecond) || idleBytesPerSecond <= 0) {
    throw new RangeError("idleBytesPerSecond must be greater than zero");
  }
  if (!Number.isFinite(idleTickMs) || idleTickMs <= 0) {
    throw new RangeError("idleTickMs must be greater than zero");
  }
  if (!Number.isSafeInteger(readChunkBytes) || readChunkBytes <= 0) {
    throw new RangeError("readChunkBytes must be a positive integer");
  }
  if (!Number.isSafeInteger(maxDownstreamBufferBytes) || maxDownstreamBufferBytes <= 0) {
    throw new RangeError("maxDownstreamBufferBytes must be a positive integer");
  }

  upstream.pause();
  const reader = new BoundedReadable(upstream);
  const spool = new DiskSpool();
  let consumerClosed = false;
  let trickling = false;
  let nextIdleReadAt = performance.now();
  let upstreamEnded = false;
  let bytesSinceYield = 0;
  let writeBackpressured = false;
  let totalUpstreamBytes = 0;
  let totalDownstreamBytes = 0;
  let peakQueuedBytes = 0;
  let upstreamBytesPerSecond = 0;
  let downstreamBytesPerSecond = 0;
  let lastRateAt = performance.now();
  let lastRateUpstreamBytes = 0;
  let lastRateDownstreamBytes = 0;
  let lastStateEmitAt = 0;

  const emitState = (force = false): void => {
    const now = performance.now();
    const rateElapsed = now - lastRateAt;
    if (rateElapsed >= 250) {
      upstreamBytesPerSecond = ((totalUpstreamBytes - lastRateUpstreamBytes) * 1000) / rateElapsed;
      downstreamBytesPerSecond = ((totalDownstreamBytes - lastRateDownstreamBytes) * 1000) / rateElapsed;
      lastRateAt = now;
      lastRateUpstreamBytes = totalUpstreamBytes;
      lastRateDownstreamBytes = totalDownstreamBytes;
    }
    if (!force && now - lastStateEmitAt < 100) return;
    lastStateEmitAt = now;
    options.onStateChange?.({
      mode: trickling ? "trickle" : "full-speed",
      queuedBytes: spool.bytes,
      peakQueuedBytes,
      downstreamBufferedBytes: downstreamBufferedBytes(downstream),
      totalUpstreamBytes,
      totalDownstreamBytes,
      upstreamBytesPerSecond,
      downstreamBytesPerSecond,
    });
  };

  const setTrickling = (value: boolean): void => {
    if (trickling === value) return;
    trickling = value;
    if (value) nextIdleReadAt = performance.now();
    emitState();
  };

  const onClose = (): void => {
    if (downstream.writableEnded) return;
    consumerClosed = true;
    upstream.destroy();
  };
  const onDrain = (): void => {
    writeBackpressured = false;
  };

  downstream.on("drain", onDrain);
  downstream.on("close", onClose);

  const canWrite = (): boolean => !writeBackpressured
    && downstreamCanAccept(downstream, maxDownstreamBufferBytes);

  try {
    while (!consumerClosed) {
      if (spool.bytes > 0 && canWrite()) {
        setTrickling(false);
        const chunk = await spool.read(readChunkBytes);
        if (chunk === null) continue;
        if (!downstream.write(chunk)) writeBackpressured = true;
        totalDownstreamBytes += chunk.length;
        emitState();
        bytesSinceYield += chunk.length;
        if (bytesSinceYield >= 1024 * 1024) {
          bytesSinceYield = 0;
          await yieldToIo();
        }
        continue;
      }

      if (spool.bytes === 0 && upstreamEnded) break;

      if (spool.bytes === 0 && canWrite()) {
        setTrickling(false);
        const chunk = await reader.read(readChunkBytes);
        if (chunk === null) {
          upstreamEnded = true;
          continue;
        }
        totalUpstreamBytes += chunk.length;
        if (!downstream.write(chunk)) writeBackpressured = true;
        totalDownstreamBytes += chunk.length;
        emitState();
        bytesSinceYield += chunk.length;
        if (bytesSinceYield >= 1024 * 1024) {
          bytesSinceYield = 0;
          await yieldToIo();
        }
        continue;
      }

      setTrickling(true);
      const waitMs = nextIdleReadAt - performance.now();
      if (waitMs > 0) {
        await waitForDrainCloseOrTimeout(downstream, Math.min(waitMs, 25));
        if (consumerClosed) throw new ConsumerClosedError();
        continue;
      }

      if (upstreamEnded) {
        await waitForDrainCloseOrTimeout(downstream, 25);
        continue;
      }

      const bytesThisTick = Math.max(1, Math.floor((idleBytesPerSecond * idleTickMs) / 1000));
      const beforeRead = performance.now();
      const chunk = await reader.read(bytesThisTick);
      if (chunk === null) {
        upstreamEnded = true;
      } else {
        totalUpstreamBytes += chunk.length;
        await spool.append(chunk);
        peakQueuedBytes = Math.max(peakQueuedBytes, spool.bytes);
        emitState(true);
        const intervalForChunk = (chunk.length / idleBytesPerSecond) * 1000;
        nextIdleReadAt = Math.max(nextIdleReadAt, beforeRead) + intervalForChunk;
      }
    }

    if (consumerClosed) throw new ConsumerClosedError();
    emitState(true);
    if (!downstream.writableEnded && !downstream.destroyed) downstream.end();
  } catch (error: unknown) {
    if (consumerClosed) throw new ConsumerClosedError();
    throw error;
  } finally {
    downstream.off("drain", onDrain);
    downstream.off("close", onClose);
    await spool.close();
  }
}

class BoundedReadable {
  private buffered: Buffer | null = null;
  private offset = 0;
  private readonly upstream: Readable;

  constructor(upstream: Readable) {
    this.upstream = upstream;
  }

  async read(maximumBytes: number): Promise<Buffer | null> {
    if (this.buffered !== null) {
      const remaining = this.buffered.length - this.offset;
      const length = Math.min(maximumBytes, remaining);
      const chunk = this.buffered.subarray(this.offset, this.offset + length);
      this.offset += length;
      if (this.offset === this.buffered.length) {
        this.buffered = null;
        this.offset = 0;
      }
      return chunk;
    }

    const chunk = await readSome(this.upstream, maximumBytes);
    if (chunk === null || chunk.length <= maximumBytes) return chunk;
    this.buffered = chunk;
    this.offset = maximumBytes;
    return chunk.subarray(0, maximumBytes);
  }
}

class DiskSpool {
  private directory: string | null = null;
  private handle: FileHandle | null = null;
  private readOffset = 0;
  private writeOffset = 0;

  get bytes(): number {
    return this.writeOffset - this.readOffset;
  }

  private async ensureOpen(): Promise<FileHandle> {
    if (this.handle !== null) return this.handle;
    this.directory = await mkdtemp(join(tmpdir(), "restream-spool-"));
    this.handle = await open(join(this.directory, "buffer.bin"), "w+");
    return this.handle;
  }

  async append(chunk: Buffer): Promise<void> {
    if (chunk.length === 0) return;
    const handle = await this.ensureOpen();
    let offset = 0;
    while (offset < chunk.length) {
      const { bytesWritten } = await handle.write(chunk, offset, chunk.length - offset, this.writeOffset);
      if (bytesWritten <= 0) throw new Error("failed to write temporary stream spool");
      offset += bytesWritten;
      this.writeOffset += bytesWritten;
    }
  }

  async read(maximumBytes: number): Promise<Buffer | null> {
    if (this.bytes === 0 || this.handle === null) return null;
    const length = Math.min(maximumBytes, this.bytes);
    const buffer = Buffer.allocUnsafe(length);
    const { bytesRead } = await this.handle.read(buffer, 0, length, this.readOffset);
    if (bytesRead <= 0) throw new Error("temporary stream spool ended unexpectedly");
    this.readOffset += bytesRead;
    if (this.readOffset === this.writeOffset) {
      this.readOffset = 0;
      this.writeOffset = 0;
      await this.handle.truncate(0);
    }
    return bytesRead === buffer.length ? buffer : buffer.subarray(0, bytesRead);
  }

  async close(): Promise<void> {
    const handle = this.handle;
    const directory = this.directory;
    this.handle = null;
    this.directory = null;
    if (handle !== null) await handle.close().catch(() => undefined);
    if (directory !== null) await rm(directory, { recursive: true, force: true }).catch(() => undefined);
  }
}

function downstreamBufferedBytes(downstream: ServerResponse): number {
  const socket = downstream.socket;
  return Math.max(
    downstream.writableLength,
    socket?.writableLength ?? 0,
    socket?.bufferSize ?? 0,
  );
}

function downstreamCanAccept(downstream: ServerResponse, maxBufferedBytes: number): boolean {
  const socket = downstream.socket;
  return !downstream.destroyed
    && !downstream.writableEnded
    && !downstream.writableNeedDrain
    && !(socket?.writableNeedDrain ?? false)
    && downstreamBufferedBytes(downstream) < maxBufferedBytes;
}

async function yieldToIo(): Promise<void> {
  await new Promise<void>((resolve) => setImmediate(resolve));
}

function waitForDrainCloseOrTimeout(downstream: ServerResponse, milliseconds: number): Promise<void> {
  if (downstream.destroyed || downstream.writableEnded) return Promise.resolve();
  return new Promise<void>((resolve, reject) => {
    let settled = false;
    const finish = (error?: Error): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      downstream.off("drain", onDrain);
      downstream.off("close", onClose);
      downstream.off("error", onError);
      if (error !== undefined) reject(error);
      else resolve();
    };
    const onDrain = (): void => finish();
    const onClose = (): void => finish(new ConsumerClosedError());
    const onError = (error: Error): void => finish(error);
    const timer = setTimeout(() => finish(), milliseconds);
    downstream.once("drain", onDrain);
    downstream.once("close", onClose);
    downstream.once("error", onError);
  });
}

async function readSome(upstream: Readable, maximumBytes: number): Promise<Buffer | null> {
  for (;;) {
    let raw: unknown = null;
    if (upstream.readableLength > 0) {
      raw = upstream.read(Math.min(maximumBytes, upstream.readableLength)) as unknown;
    } else {
      // Some Readable implementations wait for exactly n bytes on read(n).
      // Trigger a pull first, then consume whatever became available.
      upstream.read(0);
    }
    if (raw !== null) return toBuffer(raw);

    if (upstream.readableEnded) return null;
    if (upstream.destroyed) {
      throw new Error("upstream stream was destroyed before EOF");
    }

    const event = await waitForReadable(upstream);
    if (event === "end") {
      const tail: unknown = upstream.read(maximumBytes) as unknown;
      return tail === null ? null : toBuffer(tail);
    }
  }
}

function toBuffer(value: unknown): Buffer {
  if (Buffer.isBuffer(value)) return value;
  if (value instanceof Uint8Array) return Buffer.from(value.buffer, value.byteOffset, value.byteLength);
  if (typeof value === "string") return Buffer.from(value);
  throw new TypeError("upstream must be a byte stream");
}

function waitForReadable(upstream: Readable): Promise<"readable" | "end"> {
  return new Promise((resolve, reject) => {
    const cleanup = (): void => {
      upstream.off("readable", onReadable);
      upstream.off("end", onEnd);
      upstream.off("error", onError);
      upstream.off("close", onClose);
    };
    const onReadable = (): void => {
      cleanup();
      resolve("readable");
    };
    const onEnd = (): void => {
      cleanup();
      resolve("end");
    };
    const onError = (error: Error): void => {
      cleanup();
      reject(error);
    };
    const onClose = (): void => {
      cleanup();
      if (upstream.readableEnded) resolve("end");
      else reject(new Error("upstream closed before EOF"));
    };

    upstream.once("readable", onReadable);
    upstream.once("end", onEnd);
    upstream.once("error", onError);
    upstream.once("close", onClose);
  });
}

export interface OpenedUpstream {
  stream: Readable;
  headers: Headers;
  finalUrl: URL;
}

export async function openUrlStream(url: URL, signal?: AbortSignal): Promise<OpenedUpstream> {
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw new Error(`unsupported URL protocol: ${url.protocol}`);
  }

  const response = await fetch(url, {
    redirect: "follow",
    signal,
    headers: {
      "accept-encoding": "identity",
      "user-agent": "resilient-nonseekable-proxy/1",
    },
  });
  if (!response.ok || response.body === null) {
    await response.body?.cancel();
    throw new Error(`upstream returned HTTP ${response.status}`);
  }

  return {
    stream: Readable.fromWeb(response.body as NodeReadableStream<Uint8Array>),
    headers: response.headers,
    finalUrl: new URL(response.url),
  };
}

export interface RestreamOptions {
  sourceUrl: URL;
  host: string;
  port: number;
  idleBytesPerSecond: number;
  idleTickMs: number;
}

export interface RestreamServerStats {
  readonly sourceUrl: string;
  readonly finalUrl: string | null;
  readonly contentType: string | null;
  readonly activeClients: number;
  readonly totalRequests: number;
  readonly mode: "idle" | "full-speed" | "trickle" | "mixed";
  readonly spoolBytes: number;
  readonly peakSpoolBytes: number;
  readonly downstreamBufferedBytes: number;
  readonly totalUpstreamBytes: number;
  readonly totalDownstreamBytes: number;
  readonly upstreamBytesPerSecond: number;
  readonly downstreamBytesPerSecond: number;
  readonly idleBytesPerSecond: number;
  readonly idleTickMs: number;
  readonly maxDownstreamBufferBytes: number;
  readonly readChunkBytes: number;
}

export interface RunningRestreamServer {
  readonly server: Server;
  readonly localUrl: string;
  readonly stats: RestreamServerStats;
}

export interface RestreamRequestOptions {
  readonly sourceUrl: URL;
  readonly idleBytesPerSecond: number;
  readonly idleTickMs: number;
  readonly readChunkBytes?: number;
  readonly maxDownstreamBufferBytes?: number;
  readonly onUpstreamOpened?: (upstream: OpenedUpstream) => void;
  readonly onBridgeState?: (state: BridgeState) => void;
}

interface MutableRestreamServerStats {
  sourceUrl: string;
  finalUrl: string | null;
  contentType: string | null;
  activeClients: number;
  totalRequests: number;
  mode: "idle" | "full-speed" | "trickle" | "mixed";
  spoolBytes: number;
  peakSpoolBytes: number;
  downstreamBufferedBytes: number;
  totalUpstreamBytes: number;
  totalDownstreamBytes: number;
  upstreamBytesPerSecond: number;
  downstreamBytesPerSecond: number;
  idleBytesPerSecond: number;
  idleTickMs: number;
  maxDownstreamBufferBytes: number;
  readChunkBytes: number;
}

class RestreamStatsTracker {
  readonly stats: MutableRestreamServerStats;
  private readonly requests = new Map<number, BridgeState>();
  private nextRequestId = 1;
  private completedUpstreamBytes = 0;
  private completedDownstreamBytes = 0;

  constructor(options: RestreamOptions) {
    this.stats = {
      sourceUrl: options.sourceUrl.href,
      finalUrl: null,
      contentType: null,
      activeClients: 0,
      totalRequests: 0,
      mode: "idle",
      spoolBytes: 0,
      peakSpoolBytes: 0,
      downstreamBufferedBytes: 0,
      totalUpstreamBytes: 0,
      totalDownstreamBytes: 0,
      upstreamBytesPerSecond: 0,
      downstreamBytesPerSecond: 0,
      idleBytesPerSecond: options.idleBytesPerSecond,
      idleTickMs: options.idleTickMs,
      maxDownstreamBufferBytes: 256 * 1024,
      readChunkBytes: 64 * 1024,
    };
  }

  begin(): number {
    const id = this.nextRequestId++;
    this.stats.totalRequests += 1;
    this.stats.activeClients += 1;
    this.recalculate();
    return id;
  }

  upstreamOpened(upstream: OpenedUpstream): void {
    this.stats.finalUrl = upstream.finalUrl.href;
    this.stats.contentType = upstream.headers.get("content-type");
  }

  update(id: number, state: BridgeState): void {
    this.requests.set(id, state);
    this.stats.peakSpoolBytes = Math.max(this.stats.peakSpoolBytes, state.peakQueuedBytes);
    this.recalculate();
  }

  end(id: number): void {
    const state = this.requests.get(id);
    if (state !== undefined) {
      this.completedUpstreamBytes += state.totalUpstreamBytes;
      this.completedDownstreamBytes += state.totalDownstreamBytes;
      this.requests.delete(id);
    }
    this.stats.activeClients = Math.max(0, this.stats.activeClients - 1);
    this.recalculate();
  }

  private recalculate(): void {
    let spoolBytes = 0;
    let downstreamBufferedBytes = 0;
    let activeUpstreamBytes = 0;
    let activeDownstreamBytes = 0;
    let upstreamBytesPerSecond = 0;
    let downstreamBytesPerSecond = 0;
    let fullSpeed = 0;
    let trickle = 0;
    for (const state of this.requests.values()) {
      spoolBytes += state.queuedBytes;
      downstreamBufferedBytes += state.downstreamBufferedBytes;
      activeUpstreamBytes += state.totalUpstreamBytes;
      activeDownstreamBytes += state.totalDownstreamBytes;
      upstreamBytesPerSecond += state.upstreamBytesPerSecond;
      downstreamBytesPerSecond += state.downstreamBytesPerSecond;
      if (state.mode === "trickle") trickle += 1;
      else fullSpeed += 1;
    }
    this.stats.spoolBytes = spoolBytes;
    this.stats.downstreamBufferedBytes = downstreamBufferedBytes;
    this.stats.totalUpstreamBytes = this.completedUpstreamBytes + activeUpstreamBytes;
    this.stats.totalDownstreamBytes = this.completedDownstreamBytes + activeDownstreamBytes;
    this.stats.upstreamBytesPerSecond = upstreamBytesPerSecond;
    this.stats.downstreamBytesPerSecond = downstreamBytesPerSecond;
    this.stats.mode = this.requests.size === 0
      ? "idle"
      : fullSpeed > 0 && trickle > 0
        ? "mixed"
        : trickle > 0
          ? "trickle"
          : "full-speed";
  }
}

function parseCli(argv: readonly string[]): RestreamOptions {
  const positional: string[] = [];
  let host = "127.0.0.1";
  let port = 0;
  let idleBytesPerSecond = 1024;
  let idleTickMs = 250;

  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === undefined) continue;

    const takeValue = (name: string): string => {
      const value = argv[index + 1];
      if (value === undefined) throw new Error(`${name} requires a value`);
      index += 1;
      return value;
    };

    if (argument === "--host") host = takeValue("--host");
    else if (argument === "--port") port = parsePort(takeValue("--port"));
    else if (argument === "--idle-rate") {
      idleBytesPerSecond = parsePositiveInteger(takeValue("--idle-rate"), "--idle-rate");
    } else if (argument === "--idle-tick-ms") {
      idleTickMs = parsePositiveInteger(takeValue("--idle-tick-ms"), "--idle-tick-ms");
    } else if (argument === "--help" || argument === "-h") {
      printUsage();
      process.exit(0);
    } else if (argument.startsWith("-")) {
      throw new Error(`unknown option: ${argument}`);
    } else {
      positional.push(argument);
    }
  }

  const source = positional[0];
  if (source === undefined || positional.length !== 1) {
    throw new Error("exactly one upstream URL is required");
  }

  return {
    sourceUrl: new URL(source),
    host,
    port,
    idleBytesPerSecond,
    idleTickMs,
  };
}

function parsePort(value: string): number {
  const parsed = Number(value);
  if (!Number.isSafeInteger(parsed) || parsed < 0 || parsed > 65535) {
    throw new Error("--port must be an integer from 0 to 65535");
  }
  return parsed;
}

function parsePositiveInteger(value: string, name: string): number {
  const parsed = Number(value);
  if (!Number.isSafeInteger(parsed) || parsed <= 0) {
    throw new Error(`${name} must be a positive integer`);
  }
  return parsed;
}

function printUsage(): void {
  process.stdout.write(
    [
      "Usage:",
      "  bun restream.ts <url> [options]",
      "",
      "Options:",
      "  --host <host>          Listen host (default: 127.0.0.1)",
      "  --port <port>          Listen port (default: 0 = ephemeral)",
      "  --idle-rate <B/s>      Upstream rate under downstream backpressure (default: 1024)",
      "  --idle-tick-ms <ms>    Trickle pacing interval (default: 250)",
      "",
      "The stream is served directly at http://<host>:<port>/",
    ].join("\n") + "\n",
  );
}

function copyHeader(
  downstream: ServerResponse,
  headers: Headers,
  name: string,
): void {
  const value = headers.get(name);
  if (value !== null) downstream.setHeader(name, value);
}

export async function serveRestreamRequest(
  request: IncomingMessage,
  response: ServerResponse,
  options: RestreamRequestOptions,
): Promise<void> {
  if (request.method !== "GET") {
    response.writeHead(405, {
      allow: "GET",
      "content-type": "text/plain; charset=utf-8",
    });
    response.end("Only GET is supported\n");
    return;
  }

  let upstream: OpenedUpstream | null = null;
  const controller = new AbortController();
  const abortUpstream = (): void => controller.abort();
  response.once("close", abortUpstream);
  try {
    upstream = await openUrlStream(options.sourceUrl, controller.signal);
    options.onUpstreamOpened?.(upstream);

    response.statusCode = 200;
    response.setHeader("accept-ranges", "none");
    response.setHeader("cache-control", "no-store");
    response.setHeader("x-accel-buffering", "no");
    copyHeader(response, upstream.headers, "content-type");
    copyHeader(response, upstream.headers, "content-disposition");
    copyHeader(response, upstream.headers, "etag");
    copyHeader(response, upstream.headers, "last-modified");

    // Deliberately omit Content-Length. ffmpeg/libavformat uses a known
    // length as one signal that an HTTP resource may be seekable and can
    // issue follow-up Range requests. This proxy cannot seek, so advertise
    // it as a true streaming response and let Node use chunked transfer.
    request.socket.setKeepAlive(true, 1_000);
    request.socket.setNoDelay(true);

    await bridgeNonSeekableStream(upstream.stream, response, {
      idleBytesPerSecond: options.idleBytesPerSecond,
      idleTickMs: options.idleTickMs,
      readChunkBytes: options.readChunkBytes,
      maxDownstreamBufferBytes: options.maxDownstreamBufferBytes,
      onStateChange: options.onBridgeState,
    });
  } catch (error: unknown) {
    if (error instanceof ConsumerClosedError || controller.signal.aborted) return;
    const message = error instanceof Error ? error.message : String(error);
    process.stderr.write(`[stream] error: ${message}\n`);

    upstream?.stream.destroy();
    if (!response.headersSent) {
      response.writeHead(502, { "content-type": "text/plain; charset=utf-8" });
      response.end(`Upstream error: ${message}\n`);
    } else if (!response.destroyed) {
      response.destroy();
    }
  } finally {
    response.off("close", abortUpstream);
    upstream?.stream.destroy();
  }
}

export async function startRestreamServer(options: RestreamOptions): Promise<RunningRestreamServer> {
  const tracker = new RestreamStatsTracker(options);
  const server = createServer(async (request, response) => {
    const pathname = new URL(request.url ?? "/", "http://localhost").pathname;
    if (pathname !== "/") {
      response.writeHead(404, { "content-type": "text/plain; charset=utf-8" });
      response.end("Not found\n");
      return;
    }

    const requestId = tracker.begin();
    try {
      await serveRestreamRequest(request, response, {
        ...options,
        onUpstreamOpened: (upstream) => tracker.upstreamOpened(upstream),
        onBridgeState: (state) => tracker.update(requestId, state),
      });
    } finally {
      tracker.end(requestId);
    }
  });

  await new Promise<void>((resolve, reject) => {
    const onError = (error: Error): void => {
      server.off("listening", onListening);
      reject(error);
    };
    const onListening = (): void => {
      server.off("error", onError);
      resolve();
    };

    server.once("error", onError);
    server.once("listening", onListening);
    server.listen(options.port, options.host);
  });

  const address = server.address();
  if (address === null || typeof address === "string") {
    server.close();
    throw new Error("HTTP server did not expose a TCP listening address");
  }
  const printableHost = address.address.includes(":") ? `[${address.address}]` : address.address;
  return {
    server,
    localUrl: `http://${printableHost}:${address.port}/`,
    stats: tracker.stats,
  };
}

async function runCli(options: RestreamOptions): Promise<void> {
  const running = await startRestreamServer(options);
  process.stdout.write(
    `Proxying ${options.sourceUrl.href}\n` +
      `Local URL: ${running.localUrl}\n` +
      `Idle upstream rate: ${options.idleBytesPerSecond} B/s\n`,
  );
}

const isMain = process.argv[1] !== undefined && fileURLToPath(import.meta.url) === process.argv[1];
if (isMain) {
  try {
    const options = parseCli(process.argv.slice(2));
    await runCli(options);
  } catch (error: unknown) {
    const message = error instanceof Error ? error.message : String(error);
    process.stderr.write(`error: ${message}\n\n`);
    printUsage();
    process.exitCode = 1;
  }
}
