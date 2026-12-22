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
  optionalDigest,
  parse,
  proposal,
  write,
} from "./data.ts";

// The verifier authenticates attestations and exceptions. This handler
// evaluates its public digest-scoped summary. Revocation always wins.
export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("registry"),
    verifiedDigest: digest,
    trustedBuilder: flag,
    signatureValid: flag,
    revoked: flag,
    critical: count,
    high: count,
    exceptionForDigest: optionalDigest,
    exceptionUntil: integer(0, 253_402_300_799),
  });
  const result = (decision: "deny" | "hold" | "eligible", reason: string) =>
    proposal(e, "supply-chain", decision, reason);
  if (!fresh(e)) return result("hold", "stale");
  if (e.verifiedDigest !== e.subjectDigest) return result("hold", "wrong-artifact");
  if (e.revoked) return result("deny", "revoked");
  if (!e.signatureValid || !e.trustedBuilder) return result("deny", "provenance");
  if (e.critical > 0 || e.high > 2) return result("deny", "vulnerabilities");
  if (e.high === 0) return result("eligible", "clean");
  if (e.exceptionForDigest !== e.subjectDigest || e.exceptionUntil < e.expiresAt) {
    return result("deny", "exception-required");
  }
  return result("eligible", "active-exception");
}

export function handle(event: HandlerEvent<"supply-chain-input">) {
  write("supply-chain-result", decide(event.inputs["supply-chain-input"].data));
}
