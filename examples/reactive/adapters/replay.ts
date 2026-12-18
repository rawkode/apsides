import { deepStrictEqual, equal, ok } from "node:assert/strict";
import { createHash } from "node:crypto";
import type { Lab } from "./lab.ts";

export interface Adapter {
  state(): unknown;
  step(command: string, ...args: number[]): Promise<boolean>;
  evidence(): unknown;
  close?(): void;
}

// Use exactly the vectors consumed by the Quint harness. Refusal means the
// adapter did nothing to the service state, including its mutation counters.
export async function replay(
  lab: Lab,
  traces: Record<string, string[]>,
  create: (lab: Lab) => Adapter,
) {
  const evidence = [];
  for (const [name, commands] of Object.entries(traces)) {
    const adapter = create(lab);
    const denied: string[] = [];
    try {
      for (const raw of commands) {
        const match = /^(!?)([a-zA-Z]+)((?: -?[0-9]+)*)$/.exec(raw);
        ok(match && match[2]);
        const expected = match[1] !== "!";
        const args = match[3]?.trim() ? match[3].trim().split(" ").map(Number) : [];
        const before = structuredClone(adapter.state());
        const accepted = await adapter.step(match[2], ...args);
        equal(accepted, expected, name + " failed at " + raw);
        if (!expected) {
          deepStrictEqual(adapter.state(), before, "rejected action changed state at " + raw);
          denied.push(raw);
        }
      }
      evidence.push({
        name,
        steps: commands.length,
        denied,
        commandSha256: createHash("sha256").update(JSON.stringify(commands)).digest("hex"),
        observed: adapter.evidence(),
      });
    } finally {
      adapter.close?.();
    }
  }
  return evidence;
}
