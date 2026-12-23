/** Trusted platform checks receive validated data only. No project imports. */
import { evaluatePolicies, policyProfiles } from "../../kubernetes/src/policies.ts";
import type { ApsidesIR } from "../../kubernetes/src/model.ts";
import { writeOutput } from "./bun-child.ts";

try {
  const { ir, irDigest, profile }: {ir: ApsidesIR; irDigest: string; profile: keyof typeof policyProfiles} =
    JSON.parse(await Bun.stdin.text());
  if (!Object.hasOwn(policyProfiles, profile) || ir.testOnly) throw new Error("invalid lint request");
  const rules = policyProfiles[profile];
  const findings = evaluatePolicies(ir, rules);
  await writeOutput(JSON.stringify({
    schemaVersion: "apsides.dev/lint/v1", irDigest, profile, resources: ir.resources.length,
    policies: rules.map(rule => rule.id), status: findings.length ? "denied" : "passed",
    findings, limitReached: findings.length === 128, productionReady: false,
  }, null, 2) + "\n");
  if (findings.length) process.exitCode = 3;
} catch {
  process.exitCode = 1;
}
