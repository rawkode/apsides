import type { Data } from "./handlers/data.ts";
import { decide } from "./handlers/slo.ts";

// Simulation of the *consumer* checking the result on each promotion,
// including when the publisher has stopped. Callers must independently
// authenticate the current input, output and active revision first.
export function allowDryRun(
  input: Data | undefined,
  result: Data | undefined,
  expected: { subjectDigest: string; sequence: string },
  now: number,
): boolean {
  if (
    !Number.isSafeInteger(now) || !input || !result ||
    input.subjectDigest !== expected.subjectDigest || input.sequence !== expected.sequence
  ) {
    return false;
  }
  try {
    const decision = decide(input, now);
    return decision.decision === "proceed" &&
      Object.keys(result).length === Object.keys(decision).length &&
      Object.entries(decision).every(([key, value]) => Object.hasOwn(result, key) && result[key] === value);
  } catch {
    return false;
  }
}
