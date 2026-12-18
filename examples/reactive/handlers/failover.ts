import type { HandlerEvent } from "@apsides/kubernetes/handler";
import { choice, count, type Data, envelope, flag, fresh, parse, proposal, write } from "./data.ts";

// Tabletop exercise only. A flag is never proof of a fence. Another
// authority would have to establish and enforce it on every writer.
const maxLossSeconds = 30;
const recoveryDeadlineSeconds = 300;

export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("replication-monitor"),
    direction: choice("failover", "failback"),
    primary: choice("healthy", "failed", "unknown"),
    quorum: flag,
    fenced: flag,
    drained: flag,
    standbyReady: flag,
    lagSeconds: count,
    elapsedSeconds: count,
    recoveryEstimateSeconds: count,
  });
  const result = (decision: "hold" | "recommend-failover" | "recommend-failback", reason: string) =>
    proposal(e, "failover", decision, reason);
  if (!fresh(e)) return result("hold", "stale");
  if (!e.quorum || e.primary === "unknown") return result("hold", "partition");
  if (!e.fenced || !e.drained || !e.standbyReady) return result("hold", "unsafe-transfer");
  if (e.lagSeconds > maxLossSeconds) return result("hold", "data-loss-limit");
  if (e.elapsedSeconds + e.recoveryEstimateSeconds > recoveryDeadlineSeconds) {
    return result("hold", "recovery-limit");
  }
  if (e.direction === "failback") {
    if (e.lagSeconds !== 0 || e.primary !== "healthy") return result("hold", "not-synchronized");
    return result("recommend-failback", "planned-transfer");
  }
  if (e.primary !== "failed") return result("hold", "healthy-primary");
  return result("recommend-failover", "within-limits");
}

export function handle(event: HandlerEvent<"failover-input">) {
  write("failover-result", decide(event.inputs["failover-input"].data));
}
