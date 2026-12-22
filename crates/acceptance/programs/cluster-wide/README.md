# Cluster-wide objects and a second namespace

`program.tsx` declares a CustomResourceDefinition and an object of it, a
PriorityClass, a ClusterRole and its binding, and objects in two namespaces.
[`reduced/program.tsx`](reduced/program.tsx) is the same domain with only the
two objects it keeps.

The `cluster-wide` acceptance scenario deploys the first, then the second. The
running controller has to create every object and then delete the ones the
second program drops, with nothing but the access generated from them.
