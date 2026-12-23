/** Platform checks receive verified data only. No application imports. */
import { evaluatePolicies, policyProfiles } from "../../kubernetes/src/policies.ts";
import type { ApsidesIR } from "../../kubernetes/src/model.ts";
import { writeOutput } from "./bun-child.ts";
import type { ManifestLocator } from "./manifests.ts";

interface Request {
  ir: ApsidesIR;
  irDigest: string;
  profile: keyof typeof policyProfiles;
  rules?: string;
  manifest?: { file: string; text: string; indices: Record<string, number> };
  diagnostics?: boolean;
}

let diagnostics = false;
try {
  const request: Request = JSON.parse(await Bun.stdin.text());
  const { ir, irDigest, profile, rules } = request;
  diagnostics = request.diagnostics === true;
  if (!Object.hasOwn(policyProfiles, profile) || ir.testOnly) throw new Error("invalid lint request");
  const builtin = policyProfiles[profile];
  const findings = evaluatePolicies(ir, builtin);
  const policies = builtin.map(rule => rule.id);
  let platform;
  if (rules != null) {
    const { evaluateRuleFile } = await import("./compiler.ts");
    const extra = await evaluateRuleFile(rules, ir);
    policies.push(...extra.policies);
    if (new Set(policies).size !== policies.length) throw new Error("duplicate policy id across rule sets");
    findings.push(...extra.findings);
    platform = { lockDigest: extra.lockDigest, bundleDigest: extra.bundleDigest };
  }
  let reported = findings.slice(0, 128);
  if (request.manifest && reported.length) {
    const {file, text, indices} = request.manifest;
    const {objects} = await import("./manifests.ts");
    const locations: ManifestLocator[] = [];
    if (objects(text, locations).length !== ir.resources.length) throw new Error("manifest size mismatch");
    reported = reported.map(finding => {
      const index = indices[finding.resource];
      const locate = index === undefined ? undefined : locations[index];
      if (!locate) throw new Error("manifest object not found");
      return {...finding, source: {file, ...locate(finding.path)}};
    });
  }
  await writeOutput(JSON.stringify({
    schemaVersion: "apsides.dev/lint/v1", irDigest, profile, resources: ir.resources.length,
    policies, platform, status: findings.length ? "denied" : "passed",
    findings: reported, limitReached: findings.length >= 128, productionReady: false,
  }, null, 2) + "\n");
  if (findings.length) process.exitCode = 3;
} catch (error) {
  if (diagnostics && error instanceof Error) {
    const { printDiagnostics } = await import("./compiler.ts");
    printDiagnostics(error);
  }
  process.exitCode = 1;
}
