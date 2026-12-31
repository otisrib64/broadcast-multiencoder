// The small server between a browser and bme-control. Example, not a product.
//
// The browser never sees the token: this process adds it to each request. It
// passes on only the paths listed below, and it listens on this machine only.
// Before other people can reach it, add user accounts and HTTPS.
//
//   BME_CONTROL_URL=http://127.0.0.1:8080 BME_API_TOKEN=... node server.mjs
import { readFile } from "node:fs/promises";
import http from "node:http";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";

const CONTROL_URL = process.env.BME_CONTROL_URL ?? "http://127.0.0.1:8080";
const TOKEN = process.env.BME_API_TOKEN ?? "";
const PORT = Number(process.env.PORT ?? 3000);
const OWN_HOSTS = [`127.0.0.1:${PORT}`, `localhost:${PORT}`];

const READ_TIMEOUT_MS = 5_000;
// The engine may wait 1 s for the disk before it confirms a stop.
const COMMAND_TIMEOUT_MS = 8_000;
const MAX_BODY_BYTES = 100_000;

const READS = [
  /^\/api\/v1\/(info|programs|alarms|events\/history)$/,
  /^\/api\/v1\/programs\/[\w-]+(\/(config|info|audio\/mapping))?$/,
];
const EVENT_STREAM = "/api/v1/events/stream";
const COMMANDS = [
  ["POST", /^\/api\/v1\/programs\/[\w-]+\/(start|stop|contingency)$/],
  ["POST", /^\/api\/v1\/programs\/[\w-]+\/destinations\/[\w-]+\/(start|stop|reconnect)$/],
  ["PATCH", /^\/api\/v1\/programs\/[\w-]+\/(delays|output-buffer|audio\/matrix)$/],
  ["PUT", /^\/api\/v1\/programs\/[\w-]+\/audio\/mapping$/],
  ["DELETE", /^\/api\/v1\/programs\/[\w-]+\/audio\/mapping$/],
];

function isCommand(method, path) {
  return COMMANDS.some(([allowed, pattern]) => method === allowed && pattern.test(path));
}

function isRead(method, path) {
  return method === "GET" && READS.some((pattern) => pattern.test(path));
}

function sendError(response, status, error) {
  if (response.headersSent) {
    response.destroy();
    return;
  }
  response.writeHead(status, { "Content-Type": "application/json" });
  response.end(JSON.stringify({ error }));
}

function askControl(request, url, options) {
  const headers = {};
  if (TOKEN) headers.Authorization = `Bearer ${TOKEN}`;
  for (const name of ["content-type", "last-event-id"]) {
    if (request.headers[name]) headers[name] = request.headers[name];
  }
  return fetch(CONTROL_URL + url.pathname + url.search, {
    method: request.method,
    headers,
    redirect: "error",
    ...options,
  });
}

async function readBody(request) {
  const chunks = [];
  let size = 0;
  for await (const chunk of request) {
    size += chunk.length;
    if (size > MAX_BODY_BYTES) throw new Error("request body too large");
    chunks.push(chunk);
  }
  return size > 0 ? Buffer.concat(chunks) : undefined;
}

async function passOn(request, response, url, timeoutMs) {
  const body = request.method === "GET" ? undefined : await readBody(request);
  const answer = await askControl(request, url, { body, signal: AbortSignal.timeout(timeoutMs) });
  const text = await answer.text();
  response.writeHead(answer.status, {
    "Content-Type": answer.headers.get("content-type") ?? "text/plain",
    "Cache-Control": "no-store",
  });
  response.end(text);
}

async function passOnEvents(request, response, url) {
  const connection = new AbortController();
  // Without this, a closed browser tab would keep one of the 64 places for readers.
  response.on("close", () => connection.abort());
  const connecting = setTimeout(() => connection.abort(), READ_TIMEOUT_MS);
  const answer = await askControl(request, url, { signal: connection.signal });
  clearTimeout(connecting);
  response.writeHead(answer.status, {
    "Content-Type": answer.headers.get("content-type") ?? "text/plain",
    "Cache-Control": "no-store",
  });
  response.flushHeaders();
  await pipeline(Readable.fromWeb(answer.body), response);
}

async function sendPage(response) {
  const page = await readFile(new URL("index.html", import.meta.url));
  response.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
  response.end(page);
}

async function handle(request, response) {
  // Another web site can point its own name at this machine. Its Host gives it away.
  if (!OWN_HOSTS.includes(request.headers.host)) {
    return sendError(response, 403, "open this page by its local address");
  }
  const url = new URL(request.url, `http://${request.headers.host}`);
  if (request.method === "GET" && url.pathname === "/") return sendPage(response);
  if (request.method === "GET" && url.pathname === EVENT_STREAM) {
    return passOnEvents(request, response, url);
  }
  if (isRead(request.method, url.pathname)) return passOn(request, response, url, READ_TIMEOUT_MS);
  if (!isCommand(request.method, url.pathname)) return sendError(response, 404, "not available here");

  // Browsers name the page that sends a command. Only our own page may do it.
  const { origin } = request.headers;
  if (origin !== undefined && origin !== `http://${request.headers.host}`) {
    return sendError(response, 403, "commands from another site are refused");
  }
  return passOn(request, response, url, COMMAND_TIMEOUT_MS);
}

const server = http.createServer((request, response) => {
  handle(request, response).catch((error) => {
    if (request.destroyed || response.destroyed) return;
    console.error(`${request.method} ${request.url}: ${error.message}`);
    sendError(response, 502, "no answer from bme-control");
  });
});

server.listen(PORT, "127.0.0.1", () => console.log(`Open http://127.0.0.1:${PORT}`));
