import type { HandlerEvent } from "@apsides/kubernetes/handler";
import { choice, count, type Data, digest, envelope, fresh, parse, proposal, write } from "./data.ts";

// The 5-minute window is nested in the hour. The reference is collected
// for this release before rollout. 1x burn at 99.9% SLO = 1000 milli-burn.
const schema = {
  ...envelope,
  source: choice("metrics"),
  baselineForDigest: digest,
  shortRequests: count,
  shortErrors: count,
  longRequests: count,
  longErrors: count,
  baselineRequests: count,
  baselineErrors: count,
  dwellSeconds: count,
};

function rate(errors: number, requests: number) {
  if (errors > requests) throw new Error("errors exceed requests");
  const numerator = BigInt(errors);
  const denominator = BigInt(requests);
  return {
    numerator,
    denominator,
    // Ceiling is for display only. Never compare two rounded burn rates.
    display: requests === 0 ? "unknown" : String((numerator * 1_000_000n + denominator - 1n) / denominator),
  };
}

export function decide(data: Data, now?: number): Data {
  const e = parse(data, schema);
  const short = rate(e.shortErrors, e.shortRequests);
  const long = rate(e.longErrors, e.longRequests);
  const baseline = rate(e.baselineErrors, e.baselineRequests);
  const result = (decision: "proceed" | "hold" | "freeze", reason: string) => ({
    ...proposal(e, "slo", decision, reason),
    shortBurnMilli: short.display,
    longBurnMilli: long.display,
    baselineBurnMilli: baseline.display,
  });
  if (!fresh(e, now)) return result("hold", "stale");
  if (e.baselineForDigest !== e.subjectDigest) return result("hold", "wrong-baseline");
  if (e.shortErrors > e.longErrors || e.longRequests - e.shortRequests < e.longErrors - e.shortErrors) {
    return result("hold", "inconsistent-windows");
  }
  if (e.shortRequests < 1_000 || e.longRequests < 10_000 || e.baselineRequests < 10_000) {
    return result("hold", "insufficient-samples");
  }
  const windows = [short, long];
  if (windows.every((w) => w.numerator * 10_000n >= 144n * w.denominator)) return result("freeze", "fast-burn");
  if (windows.some((w) => w.numerator * 1_000n > w.denominator)) return result("hold", "over-budget");
  if (windows.some((w) => w.numerator * baseline.denominator > 2n * baseline.numerator * w.denominator)) {
    return result("hold", "release-regression");
  }
  if (e.dwellSeconds < 300) return result("hold", "dwell");
  return result("proceed", "within-budget");
}

export function handle(event: HandlerEvent<"slo-input">) {
  write("slo-result", decide(event.inputs["slo-input"].data));
}
