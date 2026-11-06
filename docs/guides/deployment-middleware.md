---
title: Deployment middleware
description: Write a typed TypeScript workflow that controls Deployment variants and Service routing.
---

Deployment middleware is a user-authored TypeScript function that controls
when reviewed Deployment variants are applied and where reviewed Services
route. The [blue/green example](https://github.com/rawkode/apsides/tree/main/examples/blue-green)
uses one replica to preview a new revision, checks Prometheus, then scales it
and switches the production Service.

Attach an imported function and its typed configuration to a Deployment:

```tsx
import blueGreen from "./blue-green.ts";

<Deployment
  metadata={{ name: "deploy", namespace: "default" }}
  spec={deploymentSpec}
  middleware={{
    handler: blueGreen,
    config: {
      service: deployService,
      preview: previewService,
      prometheus: "https://prometheus.example.com",
      maxErrorRate: 0.01,
      minRequests: 100,
    },
  }}
/>
```

The example declares its `Config` type on `DeploymentMiddleware<Config>`, so
the attachment is
checked against the function's configuration. Configuration is immutable and
can contain serializable data and references to Services managed by the same
Controller. Resource and numeric marker names are reserved by the compiler;
configuration objects cannot contain `$resource` or `$number` keys.

## Writing a workflow

The blue/green function uses the following operations:

```ts
const [green, blue] = ctx.target.variants("green", "blue");
const service = ctx.resource(ctx.config.service);
const active = await service.target([green, blue]);
const next = active?.id === green.id ? blue : green;

await next.apply({ replicas: 1 });
await next.ready();
// Route a preview Service, wait and check metrics here.
await next.apply(); // Restore the replica count from the Deployment spec.
await next.ready();
await service.routeTo(next);
```

The first installation needs its own bootstrap path: there may be no active
target yet. The complete example handles this and includes metric validation.
`apply` applies the complete reviewed Deployment template; its only dynamic
override is `replicas`. `ready` waits for the applied UID and generation to
become ready and available. `routeTo` checks them again and requires at least
one ready replica before switching the Service selector. `ctx.sleep(ms)` is a
durable wait. `ctx.fetch(url)` supports bounded HTTPS GET requests and returns
`ok`, `status`, `json()` and `text()`.

The compiler must be able to determine the possible resources and network
destinations before deployment. Variant keys must be string literals in a
direct `ctx.target.variants(...)` call. Service operations must use immutable
handles made from Service references in `ctx.config`; HTTPS origins must be
literal or come from immutable configuration. The handler must be a directly
imported function from a locked local module, with runtime imports limited to
other locked local modules. Lock the example from its directory with
`aps lock --source program.tsx --modules blue-green.ts,metrics.ts`.

Middleware runs in a sandbox with recorded effects. The controller replays the
workflow after a restart; it does not repeat a write whose outcome is unknown.
A restart during a wait can extend the wait. Ambient clocks and randomness
are unavailable. Fetch is limited to public HTTPS destinations, with no
custom authentication headers, redirects, or cluster-private addresses.

Controller activation and `/readyz` indicate that the controller can run; they
do not mean the rollout has finished. While middleware is advancing or waiting,
`/status` reports phase `progressing` and a `middleware-pending` condition.
Failures and blocked effects are reported as conditions instead.

## Review and operating boundaries

The review surface lists the physical variants, Service reads and selector
writes, replica overrides, and HTTPS origins. Platform policy must explicitly
accept the `middleware-uncontrolled-routing` risk, and must also accept
`middleware-external-selector-writers` when the middleware routes Services.
The platform must prevent other
Services, manually managed EndpointSlices or Endpoints, and direct Pod access
from routing to variants outside the workflow, and must ensure no other
writer changes a bound Service selector during the workflow.

Adding middleware to an already managed Deployment or Service, changing its
variant or Service topology, and removing it require a migration that is not
yet supported. An interrupted write with an unknown outcome blocks the
workflow and later upgrades. A sandbox timeout or invalid replay can also
leave a run unresolved and block upgrades. There is no automatic recovery for
these states.
The blue/green example retains the previous variant but does not automate
rollback. It also needs preview traffic and revision-labeled Prometheus
metrics; see its README for the exact assumptions.
