---
title: Apsides
description: Documentation for the Apsides compiled Kubernetes controller toolchain.
template: splash
hero:
  title: Compiled reactive GitOps for Kubernetes
  tagline: Author a bounded resource graph with TSX components, compile it into a fixed plan and native controller, then let privileged CI verify and deploy each generation.
  actions:
    - text: Get started
      link: /getting-started/
      icon: right-arrow
      variant: primary
    - text: Read the architecture
      link: /concepts/architecture/
      icon: open-book
      variant: minimal
---

<div class="status-strip">
  <strong>Release status</strong>
  <p>Apsides is under active implementation. Candidate builds and focused lifecycle runs exist, but Apsides is not ready for production use. Start with the <a href="/reference/status/">implementation status</a> before evaluating it for a cluster.</p>
</div>

## Try a multi-cluster release

[Compile one application for seven targets](guides/environment-delivery.md), compare EU and US staging manifests and rehearse an interrupted promotion. Then try the [twelve TypeScript handlers](../examples/reactive/README.md) for configuration, monitoring, traffic shifts and recovery. Both walkthroughs start locally.

The [environment-first roadmap](ROADMAP.md) maps each capability to tests and lists what a production deployment still needs.

## Names used by the current implementation

**Apsides** is the project. The current CLI command is `aps`; commands in this
site use that executable name. Existing `apsides.dev` schema and protocol identifiers
remain active wire names. TypeScript authoring uses `@apsides/kubernetes`.

## The working model

<div class="architecture-flow">
  <div><strong>Declare</strong><span>TSX components describe fixed resources, selected observations, rollout reactions and sandboxed event handlers.</span></div>
  <div><strong>Compile</strong><span>The source closure is evaluated with denied host permissions and becomes validated IR.</span></div>
  <div><strong>Review</strong><span>Capabilities, handler egress, force risks, lifecycle policy, release integrity and provenance are checked, and deployment binds to the reviewed surface.</span></div>
  <div><strong>Deploy</strong><span>Privileged CI stages a native controller generation, quiesces the old writer and publishes inventory.</span></div>
</div>

Reconciliation uses Kubernetes Server-Side Apply (SSA) only. Force is opt-in at
the domain or resource level and remains subject to independent policy. Resource
history is metadata-only inventory through an `InventoryStore` trait, kept in
the cluster by default or in a local SQLite file. OCI is an optional way to
distribute the new release; upgrades do not require retrieving historical OCI
artifacts.

[Follow the first local workflow →](/getting-started/)
