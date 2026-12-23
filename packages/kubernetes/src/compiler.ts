import type { ApsidesIR, DomainOptions } from "./model.ts";
import { evaluatePolicies, type KubernetesPolicy } from "./policies.ts";
import { renderTree } from "./runtime.ts";

/** This subpath is available only to the trusted compiler-generated wrapper. */
export const renderExport = (defaultExport: unknown, buildContext: { readonly provenance: DomainOptions["provenance"]; readonly sourceDigest?: string }): unknown => {
  const value = typeof defaultExport === "function" ? defaultExport(buildContext) : defaultExport;
  return renderTree(value, buildContext.provenance);
};

/** A separately locked platform policy receives only the frozen inventory.
 * The application entry point and its imports are absent from this bundle. */
export const lintExport = (rules: readonly KubernetesPolicy[], ir: ApsidesIR) => {
  if (!Array.isArray(rules) || rules.length < 1 || rules.length > 64) {
    throw new Error("export a nonempty array of at most 64 platform policies");
  }
  const snapshot = Array.from(rules, ({ id, evaluate }) => ({ id, evaluate }));
  return { policies: snapshot.map(rule => rule.id), findings: evaluatePolicies(ir, snapshot) };
};
