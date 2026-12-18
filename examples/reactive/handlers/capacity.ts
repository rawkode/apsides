import type { HandlerEvent } from "@apsides/kubernetes/handler";
import { choice, count, type Data, envelope, fresh, integer, parse, proposal, timestamp, write } from "./data.ts";

// Fixed-size EU staging policy. Budget 100 requests/s per replica, with
// ten minutes to warm up before a scheduled peak. Recompute desired state
// during the entire peak so missing the first tick cannot skip the scale-up.
const floor = 2;
const ceiling = 6;
const warmup = 600;

export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("capacity-monitor"),
    mode: choice("fixed", "hpa"),
    current: integer(0, 10_000),
    loadRps: count,
    scheduledRps: count,
    peakStart: timestamp,
    peakEnd: timestamp,
    lastChange: timestamp,
  });
  const result = (decision: "hold" | "propose" | "steady", reason: string, replicas?: number) => ({
    ...proposal(e, "capacity", decision, reason),
    replicas: replicas === undefined ? "none" : String(replicas),
  });
  if (!fresh(e)) return result("hold", "stale");
  if (e.mode === "hpa") return result("hold", "delegated");
  if (e.peakStart >= e.peakEnd || e.lastChange > e.asOf) return result("hold", "clock-or-calendar");
  const prepare = e.asOf >= e.peakStart - warmup && e.asOf < e.peakEnd;
  const required = Math.max(e.loadRps, prepare ? e.scheduledRps : 0);
  const desired = Math.max(floor, Math.ceil(required / 100));
  if (desired > ceiling || e.current > ceiling) return result("hold", "capacity-review");
  if (desired === e.current) return result("steady", "at-target", desired);
  // Do not approve a scale-down across the next preparation boundary.
  if (desired < e.current) {
    if (e.asOf - e.lastChange < 300) return result("hold", "cooldown");
    if (!prepare && e.asOf < e.peakStart && e.expiresAt > e.peakStart - warmup) {
      return result("hold", "upcoming-peak");
    }
  }
  return result("propose", prepare ? "scheduled-demand" : "current-demand", desired);
}

export function handle(event: HandlerEvent<"capacity-input">) {
  write("capacity-result", decide(event.inputs["capacity-input"].data));
}
