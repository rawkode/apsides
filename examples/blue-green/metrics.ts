import type { MiddlewareResponse } from "@apsides/kubernetes";

export function validateThresholds(minRequests: number, maxErrorRate: number): void {
  if (!Number.isSafeInteger(minRequests) || minRequests <= 0 ||
      !Number.isFinite(maxErrorRate) || maxErrorRate < 0 || maxErrorRate > 1) {
    throw new Error("invalid preview thresholds");
  }
}

export function previewErrorRateQuery(name: string, revision: string, minRequests: number): string {
  const labels = `deployment="${name}",revision="${revision}"`;
  const requests = `sum(increase(apsides_preview_requests_total{${labels}}[2m]))`;
  const errors = `sum(increase(apsides_preview_errors_total{${labels}}[2m]))`;
  return `(${errors} / ${requests}) and on() (${requests} >= ${minRequests})`;
}

type PrometheusResult = {
  status?: string;
  data?: { resultType?: string; result?: { value?: unknown }[] };
};

export async function assertHealthy(response: MiddlewareResponse, maxErrorRate: number): Promise<void> {
  if (!response.ok) throw new Error(`Prometheus request failed: ${response.status}`);
  const body = await response.json() as PrometheusResult | null;
  const results = body?.data?.result;
  const value = results?.[0]?.value;
  if (body?.status !== "success" || body.data?.resultType !== "vector" ||
      !Array.isArray(results) || results.length !== 1 || !Array.isArray(value) || value.length !== 2 ||
      typeof value[0] !== "number" || !Number.isFinite(value[0]) || value[0] <= 0 ||
      typeof value[1] !== "string" || !value[1].trim()) {
    throw new Error("Prometheus returned an invalid sample");
  }
  const errorRate = Number(value[1]);
  if (!Number.isFinite(errorRate) || errorRate < 0 || errorRate > 1 || errorRate > maxErrorRate) {
    throw new Error("preview metrics did not pass");
  }
}
