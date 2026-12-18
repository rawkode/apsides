import type { HandlerEvent } from "@apsides/kubernetes/handler";
import {
  choice,
  count,
  type Data,
  digest,
  envelope,
  flag,
  fresh,
  occurrenceId,
  parse,
  proposal,
  write,
} from "./data.ts";

// The case owner supplies only sanitized facts, a stable fingerprint,
// and the durable inbox's prior receipt state. No log text or commands.
export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("alert-inbox"),
    occurrenceId,
    fingerprint: digest,
    activeDigest: digest,
    diagnosticsDigest: digest,
    alreadyRecorded: flag,
    requests: count,
    failures: count,
    durationSeconds: count,
    rolloutInProgress: flag,
  });
  const result = (
    decision: "hold" | "duplicate" | "page" | "record",
    reason: string,
    severity: "critical" | "warning" | "none" = "none",
  ) => ({
    ...proposal(e, "incident", decision, reason),
    caseKey: e.fingerprint,
    severity,
    remediation: decision === "page" && e.rolloutInProgress ? "freeze-promotions" : "none",
  });
  if (!fresh(e)) return result("hold", "stale");
  if (e.activeDigest !== e.subjectDigest || e.diagnosticsDigest !== e.subjectDigest) {
    return result("hold", "release-mismatch");
  }
  if (e.alreadyRecorded) return result("duplicate", "case-recorded");
  if (e.failures > e.requests) throw new Error("failures exceed requests");
  if (e.requests < 100 || e.durationSeconds < 60) return result("hold", "insufficient-evidence");
  if (e.failures * 100 >= e.requests * 5) return result("page", "high-error-rate", "critical");
  return result("record", "below-page-threshold", "warning");
}

export function handle(event: HandlerEvent<"incident-input">) {
  write("incident-result", decide(event.inputs["incident-input"].data));
}
