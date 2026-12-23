import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

// cuenv enables colors in CI. CLI diagnostics must remain plain text.
const env = {...process.env, FORCE_COLOR: "1"};

for (const [file, args, code, diagnostic] of [
  ["compiler.ts", [], 2, "usage: compiler.ts SOURCE OUTPUT"],
  ["source-lock.ts", [], 2, "usage: source-lock.ts ENTRY [MODULE ...]"],
  ["compiler.ts", ["/nonexistent-private-canary/source.ts", "/nonexistent-private-canary/output"], 1, "apsides: source compilation failed"],
  ["source-lock.ts", ["/nonexistent-private-canary/source.ts"], 1, "apsides: source lock generation failed"],
] as const) {
  const result = spawnSync(process.execPath, ["--no-install", "--no-env-file", fileURLToPath(new URL(file, import.meta.url)), ...args], { encoding: "utf8", env });
  assert.equal(result.error, undefined);
  assert.equal(result.status, code);
  assert.equal(result.stdout, "");
  assert.equal(result.stderr.trim(), diagnostic);
  assert.ok(!result.stderr.includes("private-canary"));
}
console.log("Source CLI failures return bounded diagnostics and exit codes without exception traces.");

const local = spawnSync(process.execPath, ["--no-install", "--no-env-file",
  fileURLToPath(new URL("compiler.ts", import.meta.url)),
  "/missing-example/program.tsx", "/missing-example/out", "--diagnostics"], {encoding: "utf8", env});
assert.equal(local.status, 1);
assert.match(local.stderr, /^apsides \| /);
assert(!local.stderr.includes("\x1b"));
assert(!local.stderr.includes("at async"));
