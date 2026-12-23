/** Convert local, rendered Kubernetes objects to a typed, explicit TSX project. */
import { createHash } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { isNode, isScalar, LineCounter, parseAllDocuments, stringify, visit } from "yaml";
import { derivedObjectId } from "../../kubernetes/src/model.ts";
import { writeOutput } from "./bun-child.ts";
import { generateCrdTypes } from "./crds.ts";
import type { Schema } from "./kubernetes.ts";
import { MAX_MODULE_BYTES, MAX_MODULES, parseCanonicalLock, writeSourceLock } from "./source-lock.ts";
import { InputError, Parameters } from "./parameters.ts";

type ObjectValue = Record<string, unknown>;
interface Mapping {
  apiVersion: string;
  kind: string;
  plural: string;
  scope: "Namespaced" | "Cluster";
  module?: string;
  definition?: string;
  crd?: string;
  digest?: string;
}
interface Request {
  manifests: string;
  discovery?: string;
  normalize?: boolean;
  parameters?: unknown;
  domain: { id: string; namespace: string; controlNamespace: string; policyRef: string; clusterBinding: string };
}
const fail = (message: string): never => { throw new InputError(message); };
const sha = (value: string) => "sha256:" + createHash("sha256").update(value).digest("hex");
const object = (value: unknown): value is ObjectValue => value !== null && typeof value === "object" && !Array.isArray(value);
const isCrd = (v: ObjectValue) => v.apiVersion === "apiextensions.k8s.io/v1" && v.kind === "CustomResourceDefinition";
const gvk = (value: ObjectValue): string => {
  if (typeof value.apiVersion !== "string" || !/^(?:[a-z0-9][a-z0-9.-]*\/)?[a-z0-9][a-z0-9-]*$/.test(value.apiVersion)
    || typeof value.kind !== "string" || !/^[A-Z][A-Za-z0-9]{0,62}$/.test(value.kind)) {
    return fail("expected a Kubernetes apiVersion and kind");
  }
  return `${value.apiVersion}/${value.kind}`;
};

// Never interpolate YAML text into a program. Accept only data representable
// in the IR and reject dangerous object-literal keys rather than dropping them.
function plain(value: unknown, depth = 0): unknown {
  if (depth > 100) return fail("document nesting exceeds 100 levels");
  if (Array.isArray(value)) return value.map(child => plain(child, depth + 1));
  if (object(value)) {
    if (Object.hasOwn(value, "__proto__")) return fail("unsupported __proto__ key");
    return Object.fromEntries(Object.entries(value).map(([name, child]) => [name, plain(child, depth + 1)]));
  }
  if (typeof value === "bigint") value = Number(value);
  if (typeof value === "number" && (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value)))) {
    return fail("numeric field cannot be represented exactly in TypeScript");
  }
  return value;
}

export type ManifestLocator = (path: string) => { line: number; column: number };

export function objects(text: string, locations?: ManifestLocator[]): ObjectValue[] {
  if (Buffer.byteLength(text) > 8 * 1024 * 1024) return fail("manifest input exceeds 8 MiB");
  // Kubernetes' YAML-to-JSON conversion recognizes YAML 1.1 booleans and
  // octal integers (notably defaultMode), but leaves dates and times as text.
  const lineCounter = locations ? new LineCounter() : undefined;
  const documents = parseAllDocuments(text, {
    ...(lineCounter ? {lineCounter} : {}),
    intAsBigInt: true, logLevel: "silent", prettyErrors: false, schema: "yaml-1.1",
    resolveKnownTags: false, merge: false,
    customTags: tags => tags.filter(tag => typeof tag !== "string" && tag.format !== "TIME"
      && /:(?:map|seq|str|bool|int|float|null)$/.test(tag.tag)),
  });
  const values: ObjectValue[] = [];
  for (const doc of documents) {
    if (doc.errors.length || doc.warnings.length) return fail("invalid YAML, duplicate key or unsupported YAML tag");
    if (!doc.contents || (isScalar(doc.contents) && doc.contents.source === "" && doc.contents.value === null)) continue;
    visit(doc, {
      Alias() { return fail("YAML aliases are unsupported. Expand them before importing"); },
      Pair(_, pair) {
        if (!isScalar(pair.key) || typeof pair.key.value !== "string" || pair.key.value === "<<") {
          return fail("expected string keys without merges. Quote ambiguous YAML keys");
        }
      },
    });
    const value = plain(doc.toJS({ maxAliasCount: 0 }));
    if (!object(value)) return fail("expected a Kubernetes object");
    const append = (item: ObjectValue, prefix: (string | number)[]) => {
      values.push(item);
      if (!locations || !lineCounter) return;
      // A missing required field has no token. Point at the nearest
      // existing parent, preserving item offsets inside a Kubernetes List.
      locations.push(path => {
        const parts = [...prefix];
        if (/^[\w-]+(?:\.[\w-]+|\[\d+\])*$/.test(path)) {
          for (const match of path.matchAll(/[\w-]+|\[(\d+)\]/g)) {
            parts.push(match[1] === undefined ? match[0] : Number(match[1]));
          }
        }
        while (parts.length >= prefix.length) {
          const node = parts.length ? doc.getIn(parts, true) : doc.contents;
          if (isNode(node) && node.range) {
            const {line, col} = lineCounter.linePos(node.range[0]);
            return {line, column: col};
          }
          if (!parts.length) break;
          parts.pop();
        }
        return fail("could not locate the manifest object");
      });
    };
    if (value.apiVersion === "v1" && value.kind === "List") {
      if (!Array.isArray(value.items) || !value.items.every(object)) return fail("expected Kubernetes List.items");
      value.items.forEach((item, index) => append(item, ["items", index]));
    } else {
      append(value, []);
    }
  }
  return values;
}

/** Names and scopes are API contracts. Never pluralize a kind by convention. */
async function mappings(definitions: ObjectValue[]) {
  const catalogue = new URL("../../kubernetes/src/api/resources.json", import.meta.url);
  const known = new Map<string, Mapping>();
  function add(mapping: Mapping) {
    const key = gvk({ apiVersion: mapping.apiVersion, kind: mapping.kind });
    if (!/^[a-z0-9][a-z0-9-]{0,62}$/.test(mapping.plural)) return fail(`invalid REST resource for ${key}`);
    const prev = known.get(key);
    if (prev && (prev.plural !== mapping.plural || prev.scope !== mapping.scope ||
      (mapping.crd && (prev.module || (prev.crd && prev.crd !== mapping.crd))))) return fail(`conflicting REST mappings for ${key}`);
    if (!prev || mapping.crd) known.set(key, mapping);
  }
  const builtin: {resources: Mapping[]; definitions: Record<string, Schema>} = JSON.parse(await readFile(catalogue, "utf8"));
  for (const entry of builtin.resources) add(entry);
  for (const doc of definitions) {
    if (isCrd(doc)) {
      const spec = doc.spec;
      if (!object(spec) || !object(spec.names) || typeof spec.group !== "string" ||
        typeof spec.names.kind !== "string" || typeof spec.names.plural !== "string" ||
        !Array.isArray(spec.versions) || !["Cluster", "Namespaced"].includes(String(spec.scope))) return fail("invalid CRD descriptor");
      for (const version of spec.versions) {
        if (!object(version) || version.served !== true || typeof version.name !== "string") continue;
        add({ apiVersion: `${spec.group}/${version.name}`, kind: spec.names.kind, plural: spec.names.plural,
          scope: spec.scope as Mapping["scope"], crd: JSON.stringify(doc) });
      }
    } else if (doc.kind === "APIResourceList" && typeof doc.groupVersion === "string" && Array.isArray(doc.resources)) {
      for (const entry of doc.resources) {
        if (!object(entry) || typeof entry.kind !== "string" || typeof entry.name !== "string" ||
          typeof entry.namespaced !== "boolean") return fail("invalid APIResourceList entry");
        if (entry.name.includes("/") || (Array.isArray(entry.verbs) && !entry.verbs.includes("patch"))) continue;
        add({ apiVersion: doc.groupVersion, kind: entry.kind, plural: entry.name, scope: entry.namespaced ? "Namespaced" : "Cluster",
          digest: sha(JSON.stringify([doc.groupVersion, entry.kind, entry.name, entry.namespaced])) });
      }
    } else return fail("discovery input must contain CRDs or APIResourceList documents");
  }
  return {registry: known, definitions: builtin.definitions};
}

// Derive every output path from a validated, served GVK. A source lock is
// never an instruction to write to an arbitrary path.
function crdPath(mapping: Mapping) {
  return `.aps/crds/${mapping.apiVersion}/${mapping.kind}.ts`;
}

async function materialize(directory: string, mapping: Mapping, expected?: string) {
  const types = await generateCrdTypes(mapping.crd!, mapping.kind, mapping.apiVersion.split("/")[1]);
  if (expected !== undefined && sha(types) !== "sha256:" + expected) {
    return fail(`CRD type digest differs from source lock for ${mapping.kind}`);
  }
  const file = join(directory, crdPath(mapping));
  await mkdir(dirname(file), { recursive: true });
  await writeFile(file, types, {flag: "wx"});
  return file;
}

/** Rehydrate the imported project's ignored types from the same local CRDs. */
export async function prepareProject(directory: string, request: { lock: string; discovery?: string }) {
  const lock = parseCanonicalLock(request.lock);
  const {registry} = await mappings(objects(request.discovery ?? ""));
  const generated = new Map([...registry.values()].filter(m => m.crd).map(m => [crdPath(m), m]));
  for (const input of lock.inputs) {
    if (!input.path.startsWith(".aps/crds/") || input.path.split("/").length !== 5) continue;
    const mapping = generated.get(input.path);
    if (!mapping) return fail("provide the imported project’s original CRDs with --api-resources");
    await materialize(directory, mapping, input.sha256);
  }
}

function attribute(name: string, value: unknown, indent: number): string {
  if (!/^[a-zA-Z_][a-zA-Z0-9_]*$/.test(name)) return fail("invalid TSX attribute name");
  const literal = JSON.stringify(value, null, 2).replaceAll("\n", "\n" + " ".repeat(indent));
  return `${" ".repeat(indent)}${name}={${literal}}`;
}

interface Change {
  object: number;
  path: string;
  action: "omit-optional-null" | "stringify-quantity";
}

/** Optional handling for Helm output. Follow the pinned built-in schema, not
 * field names. In particular, never remove dictionary entries or CRD data. */
function normalizeBuiltin(resource: ObjectValue, definition: string, schemas: Record<string, Schema>,
                          number: number, changes: Change[]) {
  const record = (path: string, action: Change["action"]) => {
    if (changes.length >= 4096) return fail("more than 4096 normalizations. Split the input");
    changes.push({ object: number, path, action });
  };
  function walk(value: unknown, shape: Schema, path: string): unknown {
    const ref = shape.$ref?.slice("#/definitions/".length);
    if (ref === "io.k8s.apimachinery.pkg.api.resource.Quantity" && typeof value === "number") {
      record(path, "stringify-quantity");
      return String(value);
    }
    const schema = ref ? schemas[ref] : shape;
    if (!schema) return value;
    if (Array.isArray(value) && schema.items) {
      return value.map((item, i) => walk(item, schema.items!, path + "/" + i));
    }
    if (!object(value)) return value;
    for (const [key, child] of Object.entries(value)) {
      const pointer = path + "/" + key.replaceAll("~", "~0").replaceAll("/", "~1");
      const field = schema.properties && Object.hasOwn(schema.properties, key) ? schema.properties[key] : undefined;
      if (child === null && field && !field.nullable && !schema.required?.includes(key)) {
        record(pointer, "omit-optional-null");
        delete value[key];
      } else {
        const next = field ?? schema.additionalProperties;
        if (next) value[key] = walk(child, next, pointer);
      }
    }
    return value;
  }
  walk(resource, schemas[definition]!, "");
}

interface ResourceNode { name: string; text: string }

/** Keep ordinary imports in one readable file. If the complete release is
 * larger than a module, split only between resources, in source order.
 * The controller, budgets, bindings and value types remain shared. */
function projectSources(imports: string[], declarations: string[], props: string[], nodes: ResourceNode[], hasValues: boolean) {
  const files = new Map<string, string>();
  const prelude = [...imports, "", ...declarations];
  const sdk = `import { Controller${declarations.length ? ", defineResource, type Json" : ""} } from "@apsides/kubernetes";`;
  const entry = (header: string[], children: string[]) => [
    ...header, "", "export default (", "  <Controller", ...props, "  >", ...children, "  </Controller>", ");", "",
  ].join("\n");
  const source = entry([sdk, ...prelude], nodes.map(node => node.text));
  if (Buffer.byteLength(source) <= MAX_MODULE_BYTES) return {source, files};

  const bindings = (group: ResourceNode[]) => [
    ...new Set(group.map(node => node.name)), ...(hasValues ? ["releaseValues"] : []),
  ].join(", ");
  if (declarations.length) {
    prelude.unshift('import { defineResource, type Json } from "@apsides/kubernetes";');
  }
  const shared = [...prelude, "", `export { ${bindings(nodes)} };`, ""].join("\n");
  if (Buffer.byteLength(shared) > MAX_MODULE_BYTES) return fail("resource bindings exceed 1 MiB. Split the release");
  files.set("resources.ts", shared);

  const controller = ['import { Controller } from "@apsides/kubernetes";'];
  const children: string[] = [];
  const end = "\n  </>\n);\n";
  const header = (group: ResourceNode[]) => `import { ${bindings(group)} } from "./resources.ts";\n\nexport default () => (\n  <>\n`;
  let batch: ResourceNode[] = [];
  let bytes = 0;
  function flush() {
    const index = children.length + 1;
    const path = `resources-${index}.tsx`;
    files.set(path, header(batch) + batch.map(node => node.text).join("\n") + end);
    controller.push(`import Resources${index} from "./${path}";`);
    children.push(`    <Resources${index} />`);
    batch = [];
    bytes = 0;
  }
  for (const [index, node] of nodes.entries()) {
    const size = Buffer.byteLength(node.text);
    if (batch.length && bytes + size + Buffer.byteLength(header([...batch, node]) + end) > MAX_MODULE_BYTES) flush();
    if (!batch.length && size + Buffer.byteLength(header([node]) + end) > MAX_MODULE_BYTES) {
      return fail(`object ${index + 1} exceeds the 1 MiB TypeScript module limit`);
    }
    batch.push(node);
    bytes += size + 1;
  }
  flush();
  return {source: entry(controller, children), files};
}

export async function importProject(directory: string, request: Request) {
  const resources = objects(request.manifests);
  if (!resources.length || resources.length > 256) return fail("import requires 1 to 256 objects per controller");
  const {registry, definitions} = await mappings([...objects(request.discovery ?? ""), ...resources.filter(isCrd)]);
  const changes: Change[] = [];
  const used = new Map<string, { name: string; mapping: Mapping; fields: Set<string> }>();
  const parameters = new Parameters(request.parameters);
  const bindings = new Set(["Controller", "Json", "ReleaseValues"]);
  const identities = new Set<string>();
  const entries: { name: string; props: string[]; identity: string; defaultId: string }[] = [];
  const ids = new Set<string>();
  const ambiguous = new Set<string>();
  for (const [index, resource] of resources.entries()) {
    const key = gvk(resource);
    const mapping = registry.get(key);
    if (!mapping) return fail(`missing API mapping for ${key}. Supply a served CRD or APIResourceList using --api-resources`);
    const { metadata } = resource;
    if (!object(metadata) || typeof metadata.name !== "string" || !metadata.name) return fail(`object ${index + 1} needs a fixed metadata.name`);
    if (mapping.scope === "Namespaced" && metadata.namespace === undefined) metadata.namespace = request.domain.namespace;
    if ((mapping.scope === "Cluster" && metadata.namespace !== undefined) ||
        (mapping.scope === "Namespaced" && typeof metadata.namespace !== "string")) return fail(`invalid namespace for ${key}`);
    if ("finalizers" in metadata || "ownerReferences" in metadata) {
      const field = "finalizers" in metadata ? "finalizers" : "ownerReferences";
      return fail(`object ${index + 1} (${key}) declares metadata.${field}. Keep its deletion lifecycle with the existing owner`);
    }
    if (Object.keys(metadata).some(field => !["name", "namespace", "labels", "annotations"].includes(field))) {
      return fail(`object ${index + 1} (${key}) requires desired metadata only (name, namespace, labels, annotations)`);
    }
    if (object(metadata.annotations)) {
      for (const hook of ["helm.sh/hook", "argocd.argoproj.io/hook"]) {
        if (Object.hasOwn(metadata.annotations, hook)) {
          return fail(`object ${index + 1} (${key}) declares ${hook}. Keep the hook with its release owner`);
        }
      }
    }
    if (key === "v1/Secret" && ("data" in resource || "stringData" in resource)) return fail("refusing to import Secret values");
    if (Object.keys(resource).some(field => ["id", "status", "key", "children", "force", "deletionPolicy", "rolloutOn", "ref"].includes(field))) {
      return fail(`${key} contains status or a reserved authoring field`);
    }
    if (request.normalize && mapping.definition && !isCrd(resource)) {
      normalizeBuiltin(resource, mapping.definition, definitions, index + 1, changes);
    }
    const { apiVersion, kind, metadata: _, ...body } = resource;
    const group = mapping.apiVersion.includes("/") ? mapping.apiVersion.split("/")[0] : "";
    const identity = JSON.stringify([group, mapping.plural, metadata.namespace, metadata.name]);
    if (identities.has(identity)) return fail(`duplicate REST identity at object ${index + 1}`);
    identities.add(identity);
    let component = used.get(key);
    if (!component) {
      let name = mapping.kind;
      for (let i = 2; bindings.has(name); i++) name = mapping.kind + i;
      bindings.add(name);
      component = { name, mapping, fields: new Set<string>() };
      used.set(key, component);
    }
    for (const field of Object.keys(body)) component.fields.add(field);
    const props = parameters.attributes(resource, { metadata, ...body });
    const namespace = typeof metadata.namespace === "string" ? metadata.namespace : "";
    const defaultId = derivedObjectId(mapping.kind.toLowerCase(), namespace, metadata.name, request.domain.namespace);
    if (ids.has(defaultId)) ambiguous.add(defaultId);
    ids.add(defaultId);
    entries.push({name: component.name, props, identity, defaultId});
  }
  // Distinct REST objects can share a kind across groups, or a namespace
  // and name can join to the same label. Never let document order decide
  // which object keeps an ambiguous ID. No Kubernetes field is changed.
  const nodes = entries.map(({name, props, identity, defaultId}) => {
    if (ambiguous.has(defaultId)) {
      const prefix = defaultId.slice(0, 46).replace(/-+$/, "");
      const id = `${prefix}-${sha(identity).slice(-16)}`;
      if (ids.has(id)) return fail("imported resource ID collision. Split the release into separate controllers");
      ids.add(id);
      props.unshift(attribute("id", id, 6));
    }
    return {name, text: `    <${name}\n${props.join("\n")}\n    />`};
  });
  const imports: string[] = [];
  const declarations: string[] = [];
  const modules: string[] = [];
  const values = parameters.finish();
  if (values) {
    const file = join(directory, "release.values.json");
    await writeFile(file, values.json, { flag: "wx" });
    modules.push(file);
    imports.push('import releaseInput from "./release.values.json";');
    declarations.push(...values.declarations);
  }
  for (const { name, mapping, fields } of used.values()) {
    const { apiVersion, kind, scope, plural, crd } = mapping;
    let path: string;
    if (mapping.module) {
      path = `@apsides/kubernetes/${mapping.module}`;
    } else if (crd) {
      path = "./" + crdPath(mapping);
      modules.push(await materialize(directory, mapping));
    } else {
      const descriptor = { apiVersion, kind, apiResource: { plural, scope, schemaSha256: mapping.digest } };
      const props = [...fields].sort().map(field => `readonly ${JSON.stringify(field)}?: Json`);
      declarations.push(`const ${name} = defineResource<{ ${props.join("; ")} }, "${scope}">(${JSON.stringify(descriptor, null, 2)});`);
      continue;
    }
    imports.push(`import { ${name === kind ? kind : kind + " as " + name} } from ${JSON.stringify(path)};`);
  }
  const options = { ...request.domain, enforcement: "api-bound", budgets: {
    maxResources: Math.max(16, resources.length), maxInputs: 16, maxReactions: 16,
    maxObjectBytes: 1_048_576, maxQueueDepth: Math.max(32, resources.length), maxConcurrentRequests: 4,
  }};
  const props = Object.entries(options).map(([name, value]) => attribute(name, value, 4));
  const {source, files} = projectSources(imports, declarations, props, nodes, !!values);
  if (new Set(modules).size + files.size + 1 > MAX_MODULES) {
    return fail(`import exceeds ${MAX_MODULES} locked modules. Split the release`);
  }
  for (const [path, text] of files) {
    const file = join(directory, path);
    await writeFile(file, text, {flag: "wx"});
    modules.push(file);
  }
  const entry = join(directory, "program.tsx");
  await writeFile(entry, source, { flag: "wx" });
  await writeSourceLock(entry, modules);
  await writeFile(join(directory, "desired.json"), JSON.stringify(resources), { flag: "wx" });
  await writeFile(join(directory, "normalizations.json"), JSON.stringify(changes), { flag: "wx" });
}

export function yamlStream(resources: ObjectValue[]) {
  return resources.map(resource => "---\n" + stringify(resource, { schema: "yaml-1.1", lineWidth: 0 })).join("");
}

if (import.meta.main) {
  try {
    const [mode, directory] = process.argv.slice(2);
    const input = JSON.parse(await Bun.stdin.text());
    if (mode === "import" && directory) await importProject(directory, input);
    else if (mode === "prepare" && directory) await prepareProject(directory, input);
    else if (mode === "promotion") Parameters.checkPromotion(input.parameters, input.base, input.head);
    else if (mode === "yaml") await writeOutput(yamlStream(input));
    else fail("expected import, prepare, promotion or yaml");
  } catch (error) {
    console.error("aps: " + (error instanceof InputError ? error.message : "manifest processing failed"));
    process.exitCode = 1;
  }
}
