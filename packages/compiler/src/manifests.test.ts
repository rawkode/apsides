import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { compileApsides } from "./compiler.ts";
import { importProject, objects, yamlStream } from "./manifests.ts";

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
  await reject([{...config, kind: "Secret"}], /refusing to import Secret/);
  await reject([{...config, status: {}}], /reserved/);
  await reject([{...custom, force: true}], /reserved/);
  await reject([{...custom, metadata: {...metadata, namespace: "blog"}}], /invalid namespace/);
  await reject([{...custom, kind: "Unknown"}], /missing API mapping/);
  await reject([custom], /missing API mapping/, {...api, resources: [{...api.resources[0], verbs: ["get"]}]});
  await reject([custom], /conflicting REST mappings/, {...api,
    resources: [...api.resources, {...api.resources[0], name: "persons"}]});
  await reject([{...custom, "details/>": 3}], /attribute name/);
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
} finally {
  await rm(root, {recursive: true, force: true});
}
console.log("Manifest conversion, rejection and locked round-trip checks passed.");
