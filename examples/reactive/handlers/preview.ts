import type { HandlerEvent } from "@apsides/kubernetes/handler";
import {
  choice,
  type Data,
  digest,
  envelope,
  flag,
  fresh,
  integer,
  parse,
  proposal,
  timestamp,
  write,
} from "./data.ts";

const positive = integer(1, 1_000_000_000);

// One reviewed repository and PR per snapshot. The inventory reader must
// fetch the current PR directly. Absence on a listing is never a close.
export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("pr-inventory"),
    repository: choice("shop"),
    pr: positive,
    lifecycle: positive,
    currentLifecycle: positive,
    currentHead: digest,
    state: choice("open", "closed", "unknown"),
    inventoryComplete: flag,
    trusted: flag,
    profile: choice("restricted", "privileged"),
    leaseUntil: timestamp,
    quotaAvailable: flag,
  });
  const result = (decision: "hold" | "present" | "absent", reason: string) => ({
    ...proposal(e, "preview", decision, reason),
    pr: String(e.pr),
    lifecycle: String(e.lifecycle),
    profile: decision === "present" ? "restricted" : "none",
  });
  if (!fresh(e)) return result("hold", "stale");
  if (!e.inventoryComplete || e.state === "unknown") return result("hold", "incomplete-inventory");
  if (e.currentHead !== e.subjectDigest || e.currentLifecycle !== e.lifecycle) {
    return result("hold", "replaced-preview");
  }
  if (!e.trusted || e.profile !== "restricted") return result("hold", "disallowed-preview");
  if (e.state === "closed") return result("absent", "confirmed-close");
  if (e.leaseUntil <= e.asOf) return result("absent", "expired-preview");
  if (e.leaseUntil < e.expiresAt || !e.quotaAvailable) return result("hold", "lease-or-quota");
  return result("present", "eligible-preview");
}

export function handle(event: HandlerEvent<"preview-input">) {
  write("preview-result", decide(event.inputs["preview-input"].data));
}
