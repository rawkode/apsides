---
title: Apsides
description: Documentation for the Apsides compiled Kubernetes controller toolchain.
template: splash
hero:
  title: Compiled reactive GitOps for Kubernetes
  tagline: Author a bounded resource graph with TSX components, compile it into a fixed plan and native controller, then deploy it into a cluster with one command.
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

## Names used by the current implementation

**Apsides** is the project. The current CLI command is `aps`; commands in this
site use that executable name. Existing `apsides.dev` schema and protocol identifiers
remain active wire names. TypeScript authoring uses `@apsides/kubernetes`.

## The working model

<div class="architecture-flow">
  <div><strong>Declare</strong><span>TSX components describe fixed resources, selected observations, rollout reactions and sandboxed event handlers.</span></div>
  <div><strong>Compile</strong><span>The source closure is evaluated with denied host permissions and becomes validated IR.</span></div>
  <div><strong>Review</strong><span>Capabilities, handler egress, force risks and lifecycle policy are recorded in a reviewable surface that `aps diff` compares between versions.</span></div>
  <div><strong>Deploy</strong><span>`aps deploy` builds the native controller image and applies it with exactly the RBAC its capabilities need.</span></div>
</div>

Reconciliation uses Kubernetes Server-Side Apply (SSA) only. Force is opt-in at
the domain or resource level. The controller creates declared objects that are
absent and updates only objects it already owns.

[Follow the first local workflow →](/getting-started/)
