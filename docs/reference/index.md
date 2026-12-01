---
title: Reference
description: Canonical Apsides specifications, contracts, and implementation status.
---

The contract documents below are the canonical source for implementation and
review. The guide pages explain the main path; they do not replace these
contracts.

<div class="contract-grid">
  <a href="/reference/spec/">Specification</a>
  <a href="/reference/status/">Implementation status</a>
  <a href="/reference/ir-contract/">IR contract</a>
  <a href="/reference/oci-packaging/">OCI packaging</a>
  <a href="/reference/cli-distribution/">CLI distribution</a>
  <a href="/reference/toolchain/">Toolchain</a>
</div>

## Choosing a document

| Question | Read |
| --- | --- |
| What is the intended system? | [Specification](/reference/spec/) |
| How do event handlers run, and what can they reach? | [Event handlers](/guides/event-handlers/) and the [IR contract](/reference/ir-contract/#handlers-and-outputs) |
| What works today, and what remains open? | [Implementation status](/reference/status/) |
| How is a program deployed, and what does it get in the cluster? | [Build and deploy](/guides/build-and-deploy/#deploy) |
| What TypeScript can compile into IR? | [IR contract](/reference/ir-contract/) |
| How is a native image constructed? | [OCI packaging](/reference/oci-packaging/) |
| How is the CLI packaged and distributed? | [CLI distribution](/reference/cli-distribution/) |
| Which OSS tools and isolation boundaries are used? | [Toolchain](/reference/toolchain/) |
