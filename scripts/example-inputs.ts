/** The generic fixture runner preserves commands, probes and environment.
 * The nginx storefront uses its own application-level kind acceptance test. */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export const signals = "examples/fleet/signals/program.tsx";
export const fixtures = {
  "web-application": { source: "examples/web-application/program.tsx", crds: [] },
  events: { source: "examples/events/program.tsx", crds: [] },
  "fleet-signals": { source: signals, crds: [] },
  cnpg: { source: "examples/cnpg/program.tsx", crds: ["clusters"] },
  "cnpg-cleanup": { source: "examples/cnpg/cleanup/program.tsx", crds: ["clusters", "backups"] },
} as const;

/** Use fresh signed evidence even after compiling a slow seven-target fleet. */
export function compileSignals(aps: string, directory: string) {
  const cli = (...args: string[]) => JSON.parse(execFileSync(aps, ["fleet", ...args],
    {encoding: "utf8", maxBuffer: 16 << 20}));
  const catalog = JSON.parse(readFileSync("examples/fleet/catalog.json", "utf8"));
  const lock = readFileSync("examples/fleet/signals/apsides.lock.json");
  catalog.sources.application.lockDigest = "sha256:" + createHash("sha256").update(lock).digest("hex");
  const catalogPath = join(directory, "signals.json");
  writeFileSync(catalogPath, JSON.stringify(catalog), {flag: "wx"});
  const capture = join(directory, "signal-environment");
  execFileSync("python3", ["examples/fleet/demo.py", "--fixtures-only", "--output", capture]);
  const plan = cli("resolve", "--catalog", catalogPath, "--platform", join(capture, "platform.json"),
    "--snapshots", join(capture, "snapshots"));
  const planPath = join(directory, "signal-plan.json");
  writeFileSync(planPath, JSON.stringify(plan), {flag: "wx"});
  const output = join(directory, "signals");
  const review = cli("compile", "--plan", planPath, "--target", "qa", "--source", signals, "--output", output);
  return {
    source: join(output, "source/program.tsx"),
    artifact: join(output, "artifact"),
    irDigest: review.irDigest as string,
  };
}
