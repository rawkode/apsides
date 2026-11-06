# Blue/green middleware example

`program.tsx` attaches the imported `blueGreen` function to a Deployment. Its
configuration is checked against the function's `Config` type. The middleware
uses generic resource handles: it creates the first variant at the requested
size, then tests future revisions in the inactive variant at one replica. A
passing preview is scaled to the declared size before the production Service
switches. The previously active variant stays running. This example does not
automate switching back to it; manual routing changes require coordination
with the controller. `routeTo` checks the current applied UID and generation
and requires at least one ready, available replica at the time of the switch.
The Prometheus query and response handling live in `metrics.ts`, so the
rollout itself can focus on the sequence of actions.

This example assumes a preview traffic generator and two Prometheus counters,
`apsides_preview_requests_total` and `apsides_preview_errors_total`. Both must
be initialized even when there are no errors. Scrape relabeling must attach the
physical Deployment name as `deployment` and the Pod template's
`apsides.dev/revision` annotation as `revision`. Missing, ambiguous, invalid or
insufficient samples fail the rollout. A single PromQL query evaluates both
counters and the minimum-request gate at the same instant. Replace the example image and the
Prometheus URL with a workload and endpoint that meet those assumptions.
Middleware fetches currently support public HTTPS endpoints only; cluster-local
or private-address Prometheus endpoints and custom authentication headers are
not supported.

Apsides rejects other managed Services and Deployments whose selectors could
match a variant. The platform must also prevent unrelated Services,
controllers, manually managed EndpointSlices or Endpoints, and direct Pod
traffic from bypassing the declared routing; the controller cannot prove that
from its bounded permissions. The platform must
also ensure no other writer changes a bound Service's selector during a run;
reading the selector and applying a Deployment are not one atomic operation.
The review surface reports these as the `middleware-uncontrolled-routing`
and `middleware-external-selector-writers` risks.

An interrupted write whose outcome cannot be confirmed blocks the workflow and
subsequent upgrades. A sandbox timeout or invalid replay can also leave a run
unresolved and block upgrades. There is currently no automatic recovery for
these states.

The fixture runtime used by `aps test --cluster` does not yet execute
middleware; the middleware tests in this directory exercise the workflow with
simulated effects.
