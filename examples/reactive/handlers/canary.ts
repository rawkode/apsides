import type { HandlerEvent } from "@apsides/kubernetes/handler";
import {
  choice,
  count,
  type Data,
  digest,
  envelope,
  flag,
  fresh,
  integer,
  parse,
  proposal,
  write,
} from "./data.ts";
import { compare } from "./traffic.ts";

const next = { "5": "25", "25": "50", "50": "100", "100": "none" } as const;
const latency = integer(1, 60_000);

export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("canary-monitor"),
    candidateDigest: digest,
    weight: choice("5", "25", "50", "100"),
    stableWeight: integer(0, 100),
    routeAcknowledged: flag,
    // Observed traffic is independent of the requested weight. At 100%
    // the stable comparison window comes from a parallel reference probe.
    liveStableRequests: count,
    candidateRequests: count,
    stableRequests: count,
    stableErrors: count,
    candidateErrors: count,
    stableP95Ms: latency,
    candidateP95Ms: latency,
    dwellSeconds: count,
  });
  const result = (decision: "hold" | "abort" | "advance" | "complete", reason: string) => ({
    ...proposal(e, "canary", decision, reason),
    nextWeight: decision === "advance" ? next[e.weight] : decision === "abort" ? "0" : "none",
  });
  if (!fresh(e)) return result("hold", "stale");
  if (e.candidateDigest !== e.subjectDigest) return result("hold", "wrong-candidate");
  const weight = Number(e.weight);
  if (!e.routeAcknowledged || e.stableWeight + weight !== 100) return result("hold", "route-mismatch");
  const total = e.liveStableRequests + e.candidateRequests;
  if (
    !total || Math.abs(100 * e.candidateRequests - weight * total) > 2 * total ||
    (weight === 100 && e.liveStableRequests !== 0)
  ) return result("hold", "traffic-mismatch");
  const comparison = compare(e.stableRequests, e.stableErrors, e.candidateRequests, e.candidateErrors);
  if (comparison === "inconclusive") return result("hold", "insufficient-evidence");
  if (comparison === "degraded" || e.candidateP95Ms * 4 > e.stableP95Ms * 5) {
    return result("abort", "regression");
  }
  if (e.dwellSeconds < 300) return result("hold", "dwell");
  if (e.weight === "100") return result("complete", "verified-full-traffic");
  return result("advance", "stable-window");
}

export function handle(event: HandlerEvent<"canary-input">) {
  write("canary-result", decide(event.inputs["canary-input"].data));
}
