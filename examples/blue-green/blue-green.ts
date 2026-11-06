import type { DeploymentMiddleware, ResourceRef } from "@apsides/kubernetes";
import { assertHealthy, previewErrorRateQuery, validateThresholds } from "./metrics.ts";

type Config = {
  service: ResourceRef<"Service">;
  preview: ResourceRef<"Service">;
  prometheus: string;
  maxErrorRate: number;
  minRequests: number;
};

const blueGreen: DeploymentMiddleware<Config> = async (ctx) => {
  validateThresholds(ctx.config.minRequests, ctx.config.maxErrorRate);
  const service = ctx.resource(ctx.config.service);
  const [green, blue] = ctx.target.variants("green", "blue");
  const active = await service.target([green, blue]);
  const next = active?.id === green.id ? blue : green;

  if (!active) {
    await next.apply();
    await next.ready();
    await service.routeTo(next);
    return;
  }

  await next.apply({ replicas: 1 });
  await next.ready();
  await ctx.resource(ctx.config.preview).routeTo(next);
  await ctx.sleep(120_000);

  const query = previewErrorRateQuery(next.name, next.revision, ctx.config.minRequests);
  const response = await ctx.fetch(`${ctx.config.prometheus}/api/v1/query?query=${encodeURIComponent(query)}`);
  await assertHealthy(response, ctx.config.maxErrorRate);

  await next.apply();
  await next.ready();
  await service.routeTo(next);
};

export default blueGreen;
