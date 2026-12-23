import { defineResource } from "@apsides/kubernetes";

/** The type `program.tsx` defines and then creates one object of.
 * Written by hand rather than generated, so it records no schema digest. */
export const Widget = defineResource<{ readonly spec: { readonly size: number } }, "Namespaced">({
  apiVersion: "acceptance.apsides.dev/v1",
  kind: "Widget",
  apiResource: {
    plural: "widgets",
    scope: "Namespaced",
    schemaSha256: "sha256:0000000000000000000000000000000000000000000000000000000000000000",
  },
});
