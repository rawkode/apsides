/**
 * Generates `@apsides/kubernetes/<group>/<version>.ts` from the OpenAPI document of
 * one pinned Kubernetes release. The output is ignored by Git; run
 * `cuenv task install` to produce it.
 */
import { createHash } from "node:crypto";
import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const RELEASE = "v1.34.3";
const DOCUMENT = `https://raw.githubusercontent.com/kubernetes/kubernetes/${RELEASE}/api/openapi-spec/swagger.json`;
const DOCUMENT_SHA256 = "d3b0cdc2fda15c753206d25ab459dc7c12df64e2fd652b6809687471ea751c37";
/** Kinds the SDK declares itself, because hooks and reactions refer to them. */
const SDK_KINDS = new Set(["v1/ConfigMap", "v1/PersistentVolumeClaim", "v1/Service", "apps/v1/Deployment"]);

export interface Schema {
  readonly $ref?: string;
  readonly type?: string;
  readonly format?: string;
  readonly description?: string;
  readonly items?: Schema;
  readonly properties?: Readonly<Record<string, Schema>>;
  readonly additionalProperties?: Schema;
  readonly required?: readonly string[];
  readonly nullable?: boolean;
}
interface Operation { readonly "x-kubernetes-group-version-kind"?: { readonly group: string; readonly version: string; readonly kind: string } }
interface OpenApi {
  readonly paths: Readonly<Record<string, { readonly patch?: Operation }>>;
  readonly definitions: Readonly<Record<string, Schema & { readonly "x-kubernetes-group-version-kind"?: readonly { readonly group: string; readonly version: string; readonly kind: string }[] }>>;
}
interface Kind { readonly group: string; readonly version: string; readonly kind: string; readonly plural: string; readonly scope: "Cluster" | "Namespaced"; readonly definition: string }

/** Definitions whose JSON form is not what their OpenAPI entry says. */
const OPAQUE = new Map([
  ["io.k8s.apimachinery.pkg.util.intstr.IntOrString", "number | string"],
  ["io.k8s.apiextensions-apiserver.pkg.apis.apiextensions.v1.JSON", "Json"],
  ["io.k8s.apiextensions-apiserver.pkg.apis.apiextensions.v1.JSONSchemaPropsOrArray", "JSONSchemaProps | readonly JSONSchemaProps[]"],
  ["io.k8s.apiextensions-apiserver.pkg.apis.apiextensions.v1.JSONSchemaPropsOrBool", "JSONSchemaProps | boolean"],
  ["io.k8s.apiextensions-apiserver.pkg.apis.apiextensions.v1.JSONSchemaPropsOrStringArray", "JSONSchemaProps | readonly string[]"],
]);

const compare = (left: string, right: string): number => left < right ? -1 : left > right ? 1 : 0;
const identifier = (name: string): string => /^[A-Za-z_$][\w$]*$/.test(name) ? name : JSON.stringify(name);
const typeName = (definition: string): string => definition.slice(definition.lastIndexOf(".") + 1);
const target = (ref: string): string => ref.slice("#/definitions/".length);

/** The first sentence only: editors show it, and the full text would triple the output. */
const comment = (schema: Schema, indent: string): string => {
  const sentence = schema.description?.replace(/\s+/g, " ").split(/(?<=\.) /, 1)[0]?.replaceAll("*/", "*\\/");
  return sentence ? `${indent}/** ${sentence} */\n` : "";
};

const findKinds = (document: OpenApi): readonly Kind[] => {
  const definitions = new Map<string, string>();
  for (const [name, definition] of Object.entries(document.definitions)) {
    const identities = definition["x-kubernetes-group-version-kind"];
    const identity = identities?.[0];
    if (identity && identities.length === 1) definitions.set(`${identity.group}/${identity.version}/${identity.kind}`, name);
  }
  const kinds: Kind[] = [];
  for (const [path, operations] of Object.entries(document.paths)) {
    const match = /^\/(?:api|apis\/[^/]+)\/v[^/]+\/(namespaces\/\{namespace\}\/)?([a-z]+)\/\{name\}$/.exec(path);
    const identity = operations.patch?.["x-kubernetes-group-version-kind"];
    if (!match?.[2] || !identity) continue;
    const definition = definitions.get(`${identity.group}/${identity.version}/${identity.kind}`);
    if (!definition) throw new Error(`no schema for ${path}`);
    kinds.push({ ...identity, plural: match[2], scope: match[1] ? "Namespaced" : "Cluster", definition });
  }
  return kinds;
};

export const generateKubernetesModules = (document: OpenApi, schemaSha256: string): ReadonlyMap<string, string> => {
  const kinds = findKinds(document);
  // Every definition belongs to the module of its group and version, so a type
  // shared by several kinds is generated once and imported by the others.
  const modules = new Map<string, string>([["io.k8s.apimachinery.pkg.apis.meta.v1", "meta/v1"]]);
  for (const kind of kinds) modules.set(kind.definition.slice(0, kind.definition.lastIndexOf(".")), `${kind.group || "core"}/${kind.version}`);
  const moduleOf = (definition: string): string => modules.get(definition.slice(0, definition.lastIndexOf("."))) ?? "meta/v1";

  const bodies = new Map<string, string[]>();
  const imports = new Map<string, Map<string, Set<string>>>();
  const emitted = new Set<string>();
  const emit = (module: string, text: string): void => { bodies.set(module, [...bodies.get(module) ?? [], text]); };

  const typeOf = (schema: Schema, module: string): string => {
    if (schema.$ref) {
      const definition = target(schema.$ref);
      declare(definition);
      const owner = moduleOf(definition);
      if (owner !== module) {
        const owners = imports.get(module) ?? new Map<string, Set<string>>();
        imports.set(module, owners.set(owner, (owners.get(owner) ?? new Set<string>()).add(typeName(definition))));
      }
      return typeName(definition);
    }
    if (schema.type === "array" && schema.items) return `readonly ${typeOf(schema.items, module)}[]`;
    if (schema.additionalProperties) return `Readonly<Record<string, ${typeOf(schema.additionalProperties, module)}>>`;
    if (schema.type === "string" || schema.type === "boolean") return schema.type;
    if (schema.type === "integer" || schema.type === "number") return "number";
    return "Readonly<Record<string, Json>>";
  };
  const fields = (schema: Schema, module: string, omitted: readonly string[]): string => Object.entries(schema.properties ?? {})
    .filter(([name]) => !omitted.includes(name))
    .map(([name, field]) => `${comment(field, "  ")}  readonly ${identifier(name)}${schema.required?.includes(name) ? "" : "?"}: ${typeOf(field, module)};\n`)
    .join("");
  const declare = (definition: string): void => {
    if (emitted.has(definition)) return;
    emitted.add(definition);
    const schema = document.definitions[definition];
    if (!schema) throw new Error(`unresolved definition ${definition}`);
    const module = moduleOf(definition);
    const name = typeName(definition);
    const opaque = OPAQUE.get(definition);
    if (opaque) {
      if (opaque.includes("JSONSchemaProps")) declare(`${definition.slice(0, definition.lastIndexOf("."))}.JSONSchemaProps`);
      emit(module, `${comment(schema, "")}export type ${name} = ${opaque};\n`);
    } else if (schema.properties) {
      const body = fields(schema, module, []);
      emit(module, `${comment(schema, "")}export interface ${name} {\n${body}}\n`);
    } else {
      emit(module, `${comment(schema, "")}export type ${name} = ${typeOf(schema, module)};\n`);
    }
  };

  const components = new Set<string>();
  const sdkKinds = new Map<string, string[]>();
  for (const kind of kinds) {
    const module = moduleOf(kind.definition);
    const schema = document.definitions[kind.definition];
    if (!schema) throw new Error(`unresolved definition ${kind.definition}`);
    const apiVersion = kind.group ? `${kind.group}/${kind.version}` : kind.version;
    // The values of a managed Secret would be readable in the controller image.
    const secretValues = apiVersion === "v1" && kind.kind === "Secret" ? ["data", "stringData"] : [];
    const body = fields(schema, module, ["apiVersion", "kind", "metadata", "status", ...secretValues]);
    emit(module, `${comment(schema, "")}export interface ${kind.kind}Body {\n${body}}\n`);
    if (SDK_KINDS.has(`${apiVersion}/${kind.kind}`)) {
      sdkKinds.set(module, [...sdkKinds.get(module) ?? [], kind.kind]);
      continue;
    }
    components.add(module);
    const descriptor = { apiVersion, kind: kind.kind, apiResource: { plural: kind.plural, scope: kind.scope, schemaSha256: `sha256:${schemaSha256}` } };
    emit(module, `${comment(schema, "")}export const ${kind.kind} = defineResource<${kind.kind}Body, ${JSON.stringify(kind.scope)}>(${JSON.stringify(descriptor)});\n`);
  }

  const output = new Map<string, string>();
  // Importing rendered manifests needs the exact served GVK and scope. Derive
  // the catalogue from the same patch paths used for the TSX declarations.
  const catalogue = kinds.map(({ group, version, kind, plural, scope, definition }) => ({
    apiVersion: group ? `${group}/${version}` : version,
    kind, plural, scope, module: `${moduleOf(definition)}.ts`, definition,
  })).sort((a, b) => compare(`${a.apiVersion}/${a.kind}`, `${b.apiVersion}/${b.kind}`));
  // Preserve just enough structure to identify optional fields and Quantity
  // values in chart output. Keep references, including recursive definitions.
  const shape = (schema: Schema): Schema => ({
    ...(schema.$ref && {$ref: schema.$ref}),
    ...(schema.required && {required: schema.required}),
    ...(schema.nullable && {nullable: true}),
    ...(schema.properties && {properties: Object.fromEntries(Object.entries(schema.properties)
      .map(([key, child]) => [key, shape(child)]))}),
    ...(schema.items && {items: shape(schema.items)}),
    ...(schema.additionalProperties && {additionalProperties: shape(schema.additionalProperties)}),
  });
  const definitions = Object.fromEntries([...emitted, ...kinds.map(k => k.definition)].sort()
    .map(key => [key, shape(document.definitions[key]!)]));
  output.set("resources.json", JSON.stringify({resources: catalogue, definitions}) + "\n");
  for (const [module, body] of bodies) {
    const shared = [...imports.get(module) ?? []].sort(([left], [right]) => compare(left, right))
      .map(([owner, names]) => `import type { ${[...names].sort(compare).join(", ")} } from "../${owner}.ts";\n`).join("");
    const text = body.join("\n");
    output.set(`${module}.ts`, [
      `// Generated from Kubernetes ${RELEASE}. Do not edit.\n`,
      components.has(module) ? `import { defineResource } from "../../runtime.ts";\n` : "",
      /\bJson\b/.test(text) ? `import type { Json } from "../../model.ts";\n` : "",
      shared,
      sdkKinds.has(module) ? `export { ${(sdkKinds.get(module) ?? []).join(", ")} } from "../../runtime.ts";\n` : "",
      "\n",
      text,
    ].join(""));
  }
  return output;
};

const digest = (value: string | Uint8Array): string => createHash("sha256").update(value).digest("hex");

if (import.meta.main) {
  const directory = fileURLToPath(new URL("../../kubernetes/src/api", import.meta.url));
  const stamp = join(directory, ".source");
  const source = `${DOCUMENT_SHA256} ${digest(await readFile(fileURLToPath(import.meta.url)))}\n`;
  const current = await readFile(stamp, "utf8").catch(() => undefined);
  if (current !== source) {
    const response = await fetch(DOCUMENT, { signal: AbortSignal.timeout(120_000), redirect: "error" });
    if (!response.ok) throw new Error(`cannot fetch the Kubernetes ${RELEASE} OpenAPI document`);
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (digest(bytes) !== DOCUMENT_SHA256) throw new Error(`the Kubernetes ${RELEASE} OpenAPI document changed`);
    const modules = generateKubernetesModules(JSON.parse(new TextDecoder().decode(bytes)) as OpenApi, DOCUMENT_SHA256);
    await rm(directory, { recursive: true, force: true });
    for (const [name, text] of modules) {
      await mkdir(dirname(join(directory, name)), { recursive: true });
      await writeFile(join(directory, name), text);
    }
    await writeFile(stamp, source);
  }
}
