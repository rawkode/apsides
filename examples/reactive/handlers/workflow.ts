import type { HandlerEvent } from "@apsides/kubernetes/handler";
import {
  choice,
  type Data,
  digest,
  envelope,
  flag,
  fresh,
  integer,
  occurrenceId,
  parse,
  proposal,
  write,
} from "./data.ts";

const state = choice("queued", "running", "succeeded", "failed", "unknown");

// Read one durable checkpoint for two fixed parallel checks. No task
// graph, callback, command, branch name or URL can be supplied as output.
export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("webhook-inbox"),
    occurrenceId,
    authenticated: flag,
    branch: choice("main", "release", "other"),
    checkpointDigest: digest,
    tests: state,
    scan: state,
    attempts: integer(0, 3),
    temporaryResources: choice("none", "reversible", "unknown"),
  });
  const result = (
    decision: "hold" | "fan-out" | "wait" | "complete" | "retry" | "compensate" | "manual",
    reason: string,
  ) => proposal(e, "workflow", decision, reason);
  if (!fresh(e)) return result("hold", "stale");
  if (!e.authenticated || e.branch === "other" || e.checkpointDigest !== e.subjectDigest) {
    return result("hold", "untrusted-checkpoint");
  }
  const branches = [e.tests, e.scan];
  if (branches.includes("unknown") || e.temporaryResources === "unknown") {
    return result("manual", "uncertain-state");
  }
  if (e.attempts === 0) {
    if (branches.every((branch) => branch === "queued") && e.temporaryResources === "none") {
      return result("fan-out", "authorized-request");
    }
    return result("manual", "inconsistent-checkpoint");
  }
  if (branches.includes("queued") || branches.includes("running")) return result("wait", "join-pending");
  if (!branches.includes("failed")) return result("complete", "checks-passed");
  if (e.attempts < 3) return result("retry", "retry-failed-checks");
  if (e.temporaryResources === "reversible") return result("compensate", "exhausted");
  return result("manual", "exhausted");
}

export function handle(event: HandlerEvent<"workflow-input">) {
  write("workflow-result", decide(event.inputs["workflow-input"].data));
}
