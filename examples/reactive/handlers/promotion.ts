import type { HandlerEvent } from "@apsides/kubernetes/handler";
import {
  choice,
  type Data,
  envelope,
  flag,
  fresh,
  occurrenceId,
  optionalDigest,
  parse,
  proposal,
  write,
} from "./data.ts";

const wave = choice("staging", "pre-production", "production");

// Each non-empty receipt represents approved, current verification of one
// target for the candidate. The owner verifies the actual signed receipts.
// An occurrence requests exactly one edge of this frozen graph.
export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("release-inbox"),
    occurrenceId,
    requested: wave,
    testsPassed: flag,
    slo: choice("proceed", "hold", "freeze"),
    qaDigest: optionalDigest,
    stgEuDigest: optionalDigest,
    stgUsDigest: optionalDigest,
    preprodDigest: optionalDigest,
    productionDigest: optionalDigest,
    productionApproval: optionalDigest,
  });
  const hold = (reason: string) => ({ ...proposal(e, "promotion", "hold", reason), next: "none" });
  if (!fresh(e)) return hold("stale");
  if (!e.testsPassed || e.slo !== "proceed") return hold("release-gates");
  const receipts = [e.qaDigest, e.stgEuDigest, e.stgUsDigest, e.preprodDigest, e.productionDigest];
  if (receipts.some((item) => item !== "none" && item !== e.subjectDigest)) return hold("wrong-release");
  if (e.qaDigest === "none") return hold("missing-qa");
  if (e.productionDigest !== "none") return hold("already-deployed");
  const staged = e.stgEuDigest !== "none" && e.stgUsDigest !== "none";
  if (!staged && e.preprodDigest !== "none") return hold("missing-staging");
  const next = !staged ? "staging" : e.preprodDigest === "none" ? "pre-production" : "production";
  if (e.requested !== next) return hold("wrong-wave");
  if (next === "production" && e.productionApproval !== e.subjectDigest) return hold("approval-required");
  return { ...proposal(e, "promotion", "propose", "predecessors-verified"), next };
}

export function handle(event: HandlerEvent<"promotion-input">) {
  write("promotion-result", decide(event.inputs["promotion-input"].data));
}
