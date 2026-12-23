/** Validate the exact test inputs before paying for a native controller build. */
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { compileSignals, fixtures, signals } from "./example-inputs.ts";

process.chdir(resolve(import.meta.dir, ".."));
const aps = resolve(process.env.APSIDES_CLI ?? "target/debug/aps");
const args = process.argv.slice(2);
const checkOnly = args[0] === "--check-only";
if (checkOnly) args.shift();
const [selected, ...extra] = args;
assert(!extra.length && (selected === undefined || Object.hasOwn(fixtures, selected)),
  "expected [--check-only] [" + Object.keys(fixtures).join("|") + "]");
const base = resolve("work/reactor");
mkdirSync(base, {recursive: true});

for (const [name, fixture] of Object.entries(fixtures)) {
  if (selected !== undefined && selected !== name) continue;
  if (fixture.crds.length) await import("./example-types.ts");
  const work = mkdtempSync(join(base, name + "-"));
  try {
    const source = fixture.source === signals ? compileSignals(aps, work).source : fixture.source;
    const definitions = fixture.crds.flatMap(crd => ["--crd", `work/examples-api/${crd}.yaml`]);
    const checked = JSON.parse(execFileSync(aps,
      ["check", "--fixture", "--source", source, ...definitions], {encoding: "utf8"}));
    assert.equal(checked.status, "fixture-validated");
    assert.equal(checked.clusterExecuted, false);
    assert.equal(checked.testOnly, true);
    assert.equal(checked.productionReady, false);
    assert(checked.coverageCases > 0);
    console.log(JSON.stringify({example: name, ...checked}));
    if (checkOnly) continue;
    console.log(`Running ${name} with evidence under ${work}`);
    execFileSync("sh", ["scripts/reactor_fixture.sh", source, work],
      {stdio: "inherit", env: {...process.env, APSIDES_CLI: aps}});
    const results = join(work, "results");
    execFileSync(aps, ["test", "--cluster", "--release", join(work, "release"),
      "--fixture-image", join(work, "fixture-image.tar"), "--output", results, ...definitions], {stdio: "inherit"});
    const report = JSON.parse(readFileSync(join(results, "results.json"), "utf8"));
    assert.equal(report.artifact.irDigest, checked.irDigest);
    assert.equal(report.clean, true);
    assert.deepEqual(report.summary, {
      cases: checked.coverageCases, passed: checked.coverageCases, failed: 0, unsupported: 0, excluded: 0,
    });
  } finally {
    if (checkOnly) rmSync(work, {recursive: true, force: true});
  }
}
