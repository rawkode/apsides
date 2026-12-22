import type { HandlerEvent } from "@apsides/kubernetes/handler";
import { choice, count, type Data, digest, envelope, flag, fresh, parse, proposal, write } from "./data.ts";
import { compare } from "./traffic.ts";

// Green receives synthetic and mirrored requests before cutover. The route
// owner checks DNS, TLS and real service identity separately after switching.
export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("blue-green-monitor"),
    candidateDigest: digest,
    active: choice("blue", "green"),
    routeAcknowledged: flag,
    blueReady: flag,
    greenReady: flag,
    smokePassed: flag,
    blueRequests: count,
    blueErrors: count,
    greenRequests: count,
    greenErrors: count,
  });
  const result = (
    decision: "switch-green" | "retain-blue" | "keep-green" | "rollback-blue" | "hold",
    reason: string,
  ) => proposal(e, "blue-green", decision, reason);
  if (!fresh(e)) return result("hold", "stale");
  if (e.candidateDigest !== e.subjectDigest) return result("hold", "wrong-candidate");
  if (!e.routeAcknowledged || !e.blueReady) return result("hold", "route-or-backup-unavailable");
  const comparison = compare(e.blueRequests, e.blueErrors, e.greenRequests, e.greenErrors);
  if (comparison === "inconclusive") return result("hold", "insufficient-evidence");
  if (!e.smokePassed || !e.greenReady || comparison === "degraded") {
    return result(e.active === "blue" ? "retain-blue" : "rollback-blue", "unhealthy-green");
  }
  return result(e.active === "blue" ? "switch-green" : "keep-green", "healthy-green");
}

export function handle(event: HandlerEvent<"blue-green-input">) {
  write("blue-green-result", decide(event.inputs["blue-green-input"].data));
}
