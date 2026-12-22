// Synthetic facts for downstream simulations only. Each owner recomputes
// the policy from its own facts at the point of action. In-memory equality
// models an authenticated snapshot. It cannot authenticate real input.
import { isDeepStrictEqual } from "node:util";
import type { Data } from "../handlers/data.ts";
import fixtures from "../fixtures.json" with { type: "json" };

export { fixtures };
export const start = Number(fixtures.slo.input.asOf);
export const candidate = fixtures.slo.input.subjectDigest;
export const other = "sha256:" + "a".repeat(64);

export type Review = { readonly input: Data; readonly result: Data; readonly generation: number };

export function capture(input: Data, result: Data, generation: number): Review {
  return Object.freeze({
    input: Object.freeze({ ...input }),
    result: Object.freeze({ ...result }),
    generation,
  });
}

export function matches(review: Review, current: Review, now: number): boolean {
  const { asOf, expiresAt } = current.input;
  return Number.isSafeInteger(now) && Number(asOf) <= now && now < Number(expiresAt) &&
    isDeepStrictEqual(current, review);
}
