/**
 * Reference and candidate windows come from the same adapter. A missing
 * sample never counts as a zero error rate. Require at least 1000 requests
 * on each side and a healthy reference before making a comparison.
 */
export function compare(
  stableRequests: number,
  stableErrors: number,
  candidateRequests: number,
  candidateErrors: number,
): "inconclusive" | "degraded" | "healthy" {
  if (stableErrors > stableRequests || candidateErrors > candidateRequests) {
    throw new Error("errors exceed requests");
  }
  if (Math.min(stableRequests, candidateRequests) < 1_000) return "inconclusive";
  if (stableErrors * 100 >= stableRequests) return "inconclusive";
  if (candidateErrors * 100 >= candidateRequests) return "degraded";
  // Test a rise of at least 0.5 percentage points without rounding near
  // the threshold. The products can exceed Number.MAX_SAFE_INTEGER.
  const stable = BigInt(stableRequests);
  const candidate = BigInt(candidateRequests);
  const delta = BigInt(candidateErrors) * stable - BigInt(stableErrors) * candidate;
  return delta * 200n >= stable * candidate ? "degraded" : "healthy";
}
