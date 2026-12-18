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

function burn(errors: number, requests: number): number {
  if (errors > requests) throw new Error("errors exceed requests");
  return requests === 0 ? 0 : Math.ceil(errors * 1_000_000 / requests);
}

export function decide(data: Data, now?: number): Data {
  const e = parse(data, schema);
  const short = burn(e.shortErrors, e.shortRequests);
  const long = burn(e.longErrors, e.longRequests);
  const baseline = burn(e.baselineErrors, e.baselineRequests);
  const result = (decision: "proceed" | "hold" | "freeze", reason: string) => ({
    ...proposal(e, "slo", decision, reason),
    shortBurnMilli: e.shortRequests ? String(short) : "unknown",
    longBurnMilli: e.longRequests ? String(long) : "unknown",
    baselineBurnMilli: e.baselineRequests ? String(baseline) : "unknown",
  });
  if (!fresh(e, now)) return result("hold", "stale");
  if (e.baselineForDigest !== e.subjectDigest) return result("hold", "wrong-baseline");
  if (e.shortErrors > e.longErrors || e.longRequests - e.shortRequests < e.longErrors - e.shortErrors) {
    return result("hold", "inconsistent-windows");
  }
  if (e.shortRequests < 1_000 || e.longRequests < 10_000 || e.baselineRequests < 10_000) {
    return result("hold", "insufficient-samples");
  }
  if (short >= 14_400 && long >= 14_400) return result("freeze", "fast-burn");
  if (short > 1_000 || long > 1_000) return result("hold", "over-budget");
  if (Math.max(short, long) > 2 * baseline) return result("hold", "release-regression");
  if (e.dwellSeconds < 300) return result("hold", "dwell");
  return result("proceed", "within-budget");
}

export function handle(event: HandlerEvent<"slo-input">) {
  write("slo-result", decide(event.inputs["slo-input"].data));
}
