// Private, single-request pipe for the Rust integration test. Only synthetic
// observations cross it. A worker never receives the pipe or any credentials.
import { readSync, writeSync } from "node:fs";
import { equal, ok } from "node:assert/strict";
import type { Data } from "../handlers/data.ts";

function send(request: unknown) {
  const line = new TextEncoder().encode(JSON.stringify(request) + "\n");
  ok(line.byteLength <= 65536, "oversized adapter request");
  for (let offset = 0; offset < line.byteLength;) {
    const written = writeSync(1, line.subarray(offset));
    ok(written > 0, "closed engine pipe");
    offset += written;
  }
}

// Keep the send and acknowledgement synchronous. Concurrent HTTP owners
// cannot consume another worker's reply.
export function compare(id: string, invocation: string, data: Data, result: Data | null) {
  send({ op: "compare", id, invocation, data, result });
  const reply = new Uint8Array(5);
  for (let offset = 0; offset < reply.length;) {
    const count = readSync(0, reply.subarray(offset));
    ok(count > 0, "missing engine acknowledgement");
    offset += count;
  }
  equal(new TextDecoder().decode(reply), "true\n");
}

export function done(report: unknown) {
  send({ op: "done", report });
}
