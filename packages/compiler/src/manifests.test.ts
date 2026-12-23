import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rename, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { compileApsides } from "./compiler.ts";
import { importProject, objects, prepareProject, yamlStream, type ManifestLocator } from "./manifests.ts";
import { refreshSourceLock } from "./source-lock.ts";

const locations: ManifestLocator[] = [];
const inventory = objects([
  "---", "# empty", "---", "apiVersion: v1", "kind: List", "items:",
  "- kind: ConfigMap", "  metadata: {name: first}",
  "- kind: Pod", "  spec:", "    containers:", "      - image: nginx:latest",
  "---", '  {"kind":"Service"}',
].join("\r\n"), locations);
assert.deepEqual(inventory.map(r => r.kind), ["ConfigMap", "Pod", "Service"]);
assert.deepEqual(locations[0]?.("metadata.name"), {line: 8, column: 20});
assert.deepEqual(locations[1]?.("spec.containers[0].image"), {line: 12, column: 16});
assert.deepEqual(locations[1]?.("spec.containers[0].resources.requests.cpu"), {line: 12, column: 9});
assert.deepEqual(locations[1]?.("metadata.labels"), {line: 9, column: 3});
assert.deepEqual(locations[2]?.("metadata"), {line: 14, column: 3});

const values = { mapped: "on", when: "2027-01-01", quantity: "1e3", time: "1:30", "yes": "no", numeric: "001" };
assert.deepEqual(objects(yamlStream([values])), [values]);
assert.deepEqual(objects("---\n# skip\n---\nmode: 0644\nflag: yes\ndate: 2025-01-01\ntime: 1:30\n---\n"),
  [{ mode: 420, flag: true, date: "2025-01-01", time: "1:30" }]);
for (const invalid of [
  "a: 1\na: 2", "a: .inf", "a: 9007199254740993", "a: !unsafe demo", "a: !!binary c2VjcmV0",
  "a: &a 1\nb: *a", "a: { __proto__: {} }", "1: hidden", "[not, an, object]", "null",
  "apiVersion: v1\nkind: List\nitems: [null]",
]) assert.throws(() => objects(invalid), invalid);

const domain = {id: "imported", namespace: "blog", controlNamespace: "apsides-system",
  clusterBinding: "offline", policyRef: "platform/imported"};
const metadata = {name: "demo"};
const config = {apiVersion: "v1", kind: "ConfigMap", metadata, data: {
  message: '">{}`${Date.now()}`</ConfigMap>\\u0000\n<Controller id="extra" />',
  ...values,
}};
const custom = {apiVersion: "demo.dev/v2", kind: "Person", metadata, details: {contact: "test"}};
const api = {apiVersion: "v1", kind: "APIResourceList", groupVersion: "demo.dev/v2",
  resources: [{name: "people", kind: "Person", namespaced: false, verbs: ["patch"]},
              {name: "people/status", kind: "Person", namespaced: false, verbs: ["patch"]}]};
const root = await mkdtemp(join(tmpdir(), "aps-import-"));
try {
  const reject = async (input: Record<string, unknown>[], expected: RegExp, mapping: object = api) => {
    await assert.rejects(importProject(root, {domain, manifests: yamlStream(input), discovery: JSON.stringify(mapping)}), expected);
  };
  await reject([], /1 to 256/);
  await reject([config, config], /duplicate REST identity/);
  await reject([{...config, metadata: {generateName: "test-"}}], /fixed metadata.name/);
  await reject([{...config, metadata: {...metadata, uid: "live"}}], /desired metadata/);
  for (const field of ["finalizers", "ownerReferences"]) {
    await reject([{...config, metadata: {...metadata, [field]: ["controller.example/preserve"]}}],
      new RegExp("metadata\\." + field + ".*deletion lifecycle"));
  }
  for (const hook of ["helm.sh/hook", "argocd.argoproj.io/hook"]) {
    await reject([config, {...config, metadata: {name: "migration", annotations: {[hook]: "pre-install"}}}],
      /object 2 .*Keep the hook with its release owner/);
  }
  await reject([{...config, kind: "Secret"}], /refusing to import Secret/);
  await reject([{...config, status: {}}], /reserved/);
  await reject([{...custom, force: true}], /reserved/);
  await reject([{...custom, metadata: {...metadata, namespace: "blog"}}], /invalid namespace/);
  await reject([{...custom, kind: "Unknown"}], /missing API mapping/);
  await reject([custom], /missing API mapping/, {...api, resources: [{...api.resources[0], verbs: ["get"]}]});
  await reject([custom], /conflicting REST mappings/, {...api,
    resources: [...api.resources, {...api.resources[0], name: "persons"}]});
  await reject([{...custom, "details/>": 3}], /attribute name/);
  // A chart may use YAML null on an optional field, and a JSON number
  // where the API stores a Quantity string. Preserve arbitrary maps, CRDs,
  // mandatory fields and misspellings for subsequent validation.
  const job = {apiVersion: "batch/v1", kind: "Job", metadata: {...metadata, annotations: null},
    spec: {template: {spec: {priorityClassName: null, containers: [{name: null, volumeMouts: null,
      volumeMounts: null, resources: {limits: {cpu: 1, memory: "32Mi"}}}]}}}};
  const chart = [job, {...custom, details: {priorityClassName: null, cpu: 1}},
    {...config, data: {priorityClassName: null}}];
  for (const normalize of [false, true]) {
    const dir = join(root, normalize ? "normalized" : "unmodified");
    await mkdir(dir);
    await importProject(dir, {domain, manifests: yamlStream(chart), discovery: JSON.stringify(api), normalize});
    const desired = JSON.parse(await readFile(join(dir, "desired.json"), "utf8"));
    const changes = JSON.parse(await readFile(join(dir, "normalizations.json"), "utf8"));
    assert.deepEqual(changes, normalize ? [
      {object: 1, path: "/metadata/annotations", action: "omit-optional-null"},
      {object: 1, path: "/spec/template/spec/priorityClassName", action: "omit-optional-null"},
      {object: 1, path: "/spec/template/spec/containers/0/volumeMounts", action: "omit-optional-null"},
      {object: 1, path: "/spec/template/spec/containers/0/resources/limits/cpu", action: "stringify-quantity"},
    ] : []);
    assert.deepEqual(desired[1].details, {priorityClassName: null, cpu: 1});
    assert.deepEqual(desired[2].data, {priorityClassName: null});
    const container = desired[0].spec.template.spec.containers[0];
    assert.equal(container.name, null);
    assert.equal(container.volumeMouts, null);
    assert.equal(container.resources.limits.cpu, normalize ? "1" : 1);
  }
  const list = {apiVersion: "v1", kind: "List", items: [config, custom]};
  await importProject(root, {domain, manifests: JSON.stringify(list), discovery: JSON.stringify(api)});
  const output = join(root, "compiled");
  await compileApsides(join(root, "program.tsx"), output);
  const ir = JSON.parse(await readFile(join(output, "ir.json"), "utf8"));
  assert.equal(ir.resources.length, 2);
  const [cm, person] = ir.resources;
  assert.deepEqual(cm.desired, {...config, metadata: {...metadata, namespace: "blog"}});
  assert.deepEqual(person.desired, custom);
  assert.equal(person.apiResource.plural, "people");
  assert.equal(person.apiResource.scope, "Cluster");

  // The UTF-8 size exceeds one module even though the two string lengths
  // add up to fewer than 500,000 code units. Both use the same release input.
  const large = join(root, "large");
  await mkdir(large);
  const parts = ["ü".repeat(280_000), "☁".repeat(187_000)].map((text, i) => ({
    apiVersion: "v1", kind: "ConfigMap", metadata: {name: `part-${i}`, namespace: "blog"},
    data: {message: "hello", text},
  }));
  const message = parts.map(({apiVersion, kind, metadata}) => ({apiVersion, kind, ...metadata, path: "/data/message"}));
  const items = [...parts, custom];
  await importProject(large, {
    domain, discovery: JSON.stringify(api), parameters: {MESSAGE: message},
    manifests: JSON.stringify({apiVersion: "v1", kind: "List", items}),
  });
  const largeLock = JSON.parse(await readFile(join(large, "apsides.lock.json"), "utf8"));
  assert.deepEqual(largeLock.inputs.map((input: {path: string}) => input.path),
    ["program.tsx", "release.values.json", "resources-1.tsx", "resources-2.tsx", "resources.ts"]);
  for (const {path} of largeLock.inputs) assert((await readFile(join(large, path))).length <= 1_048_576);
  await compileApsides(join(large, "program.tsx"), join(large, "compiled"));
  const plan = JSON.parse(await readFile(join(large, "compiled/ir.json"), "utf8"));
  assert.equal(plan.resources.length, items.length);
  for (const item of items) {
    const row = plan.resources.find((r: {name: string}) => r.name === item.metadata.name);
    assert.deepEqual(row.desired, item);
    assert.match(row.source.file, /^resources-[12]\.tsx$/);
  }
  await reject([{...config, data: {text: "x".repeat(1_048_576)}}], /object 1 exceeds the 1 MiB/);

  // Different groups may expose the same kind and object name. Even
  // within one group, namespace/name boundaries can yield the same ID.
  const records = [
    custom, {...custom, apiVersion: "other.example/v1"},
    // Deployment is also a valid custom kind, with no Pod template.
    {apiVersion: "demo.dev/v2", kind: "Deployment", metadata, spec: {region: "eu"}},
    {apiVersion: "other.example/v1", kind: "Deployment", metadata, spec: {region: "us"}},
    {...config, metadata: {name: "b-c", namespace: "a"}},
    {...config, metadata: {name: "c", namespace: "a-b"}},
    config,
  ];
  const catalogue = yamlStream([api.groupVersion, "other.example/v1"].map(groupVersion => ({
    ...api, groupVersion,
    resources: [...api.resources, {name: "deployments", kind: "Deployment", namespaced: true, verbs: ["patch"]}],
  })));
  const identities = async (folder: string, items: typeof records) => {
    const dir = join(root, folder);
    await mkdir(dir);
    await importProject(dir, {domain, discovery: catalogue, manifests: yamlStream(items)});
    await compileApsides(join(dir, "program.tsx"), join(dir, "plan"));
    const {resources} = JSON.parse(await readFile(join(dir, "plan/ir.json"), "utf8"));
    const fixtures = JSON.parse(await readFile(join(dir, "plan/fixtures.json"), "utf8"));
    assert.deepEqual(fixtures.workloadSubstitutions, []);
    const ids = new Map<string, string>();
    for (const {id, desired} of resources) {
      assert.match(id, /^[a-z0-9][a-z0-9-]{0,62}$/);
      ids.set(JSON.stringify([desired.apiVersion, desired.kind, desired.metadata.namespace, desired.metadata.name]), id);
    }
    assert.equal(ids.size, records.length);
    assert.equal(new Set(ids.values()).size, records.length);
    assert.equal(ids.get(JSON.stringify(["v1", "ConfigMap", "blog", "demo"])), cm.id);
    return ids;
  };
  assert.deepEqual(await identities("forward", records), await identities("reverse", records.toReversed()));

  const crd = {
    apiVersion: "apiextensions.k8s.io/v1", kind: "CustomResourceDefinition",
    metadata: {name: "people.demo.dev"},
    spec: {group: "demo.dev", scope: "Cluster", names: {kind: "Person", plural: "people"},
      versions: [{name: "v2", served: true, storage: true, schema: {openAPIV3Schema: {
        type: "object", properties: {details: {type: "object", properties: {contact: {type: "string"}}}},
      }}}]},
  };
  const project = join(root, "typed");
  const clean = join(root, "clean");
  await mkdir(project);
  await mkdir(clean);
  const discovery = JSON.stringify(crd);
  await importProject(project, {domain, discovery, manifests: JSON.stringify(custom)});
  const module = ".aps/crds/demo.dev/v2/Person.ts";
  const path = join(project, "apsides.lock.json");
  const lock = await readFile(path, "utf8");
  await assert.rejects(prepareProject(clean, {lock}), /original CRDs/);
  await assert.rejects(prepareProject(clean, {lock, discovery: discovery.replace("string", "number")}), /digest differs/);
  await prepareProject(clean, {lock, discovery});
  assert.deepEqual(await readFile(join(project, module)), await readFile(join(clean, module)));
  const entry = join(project, "program.tsx");
  await writeFile(entry, (await readFile(entry, "utf8")) + "\n");
  await refreshSourceLock(entry);
  const updated = JSON.parse(await readFile(path, "utf8"));
  assert.deepEqual(updated.inputs[0], JSON.parse(lock).inputs[0]);
  assert.notEqual(updated.inputs[1].sha256, JSON.parse(lock).inputs[1].sha256);
  await rename(path, path + ".original");
  await symlink(path + ".original", path);
  await assert.rejects(refreshSourceLock(entry), /invalid source lock/);
} finally {
  await rm(root, {recursive: true, force: true});
}
console.log("Manifest conversion, rejection and locked round-trip checks passed.");
