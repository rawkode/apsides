# Stateful, node-local and batch workloads

[program.tsx](program.tsx) uses the versioned Kubernetes components directly.
The `satisfies JobSpec` expression checks the shared Job template while you
edit it. The same `httpService` helper supplies named ports, a selector,
resources, a hardened Pod template and readiness probes for two controllers.

| Workload | Contract |
| --- | --- |
| StatefulSet | Two stable Pod names, a headless Service and a disruption budget of one available replica |
| DaemonSet | One server per eligible node, with a Service that routes only to local endpoints |
| Job | Run `nginx -t -q` once to validate the image's configuration |
| CronJob | Reuse the same template, with a bounded deadline and simultaneous runs forbidden |

Run these commands from the repository root after building the CLI.

```sh
aps=target/debug/aps
work=$(mktemp -d)
entry=examples/workloads/program.tsx
"$aps" compile --source "$entry" --output "$work/plan"
"$aps" lint --artifact "$work/plan" --profile application
"$aps" render --artifact "$work/plan" --profile application --directory "$work/site"
kubectl kustomize "$work/site"
```

No cluster credentials are needed. To see a typed policy failure, change
`concurrencyPolicy` to `"Allow"` and run
`target/debug/aps preview --source examples/workloads/program.tsx --diagnostics`.
The program's `platform/scheduled-checks` rule also rejects deadlines over
ten minutes. Restore the original source after the experiment.

The namespace enforces the restricted Pod Security Standard. The network
policy allows HTTP from the same namespace and denies Pod egress on
clusters that enforce NetworkPolicy. The headless Service gives the
StatefulSet a network identity. Its port is 8080 because DNS resolves
directly to Pod addresses. The node-local Service translates port 80 to
8080. To test `policies.servicePorts`, change the second argument of
`site("stable-site", 8080)` to 80. Preview flags the exact Service port.
The rule also checks the target and protocol on each selected Pod template.
This example needs no persistent storage.
The Job name includes an image digest suffix because Kubernetes treats
its Pod template as immutable. Increment the name's version when changing
other template fields and review pruning of the old Job.

The schedule is suspended by default. The
[disposable kind test](../../docs/guides/typescript-authoring.md#test-the-sites-on-kind)
creates one manual Job from the CronJob, checks both completions and
requests HTTP from each server. It then reapplies the same manifests and
checks that the completed Jobs, controllers and server Pods retain their
identities. It does not wait for the daily schedule.
