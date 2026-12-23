import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { compileApsides } from "./compiler.ts";
import { importProject } from "./manifests.ts";
import { Parameters } from "./parameters.ts";
import { refreshSourceLock, snapshotEdits } from "./source-lock.ts";
import { parseValues } from "./values.ts";

assert.deepEqual(parseValues('{"image":"ref","disable":false,"replicas":0}'), {image: "ref", disable: false, replicas: 0});
for (const text of [
  '[]', 'null', '"image"', '{"image":null}', '{"image":{}}', '{"a":[]}', '{"a":1.2}', '{"a":9007199254740993}',
  '{"a":1.00000000000000001}', '{"a":1e-400}', '{"a":-1e-400}', '{"a":1e1}',
  '{"image":"one","\\u0069mage":"two"}', '{"__proto__":1}', '{"bad.key":1}', '{"a":0};throw new Error()',
]) assert.throws(() => parseValues(text), text);

for (const field of ["containers", "initContainers", "ephemeralContainers"]) {
  const target = {apiVersion: "v1", kind: "Pod", name: "web", namespace: "apps", path: `/spec/${field}/0/image`};
  const revision = (image: string) => [{
    apiVersion: "v1", kind: "Pod", metadata: {name: "web", namespace: "apps"},
    spec: {[field]: [{name: "app", image}, {name: "sidecar", image: "helper:latest"}]},
  }];
  const parameters = {image: [target]};
  const pinned = revision("app@sha256:" + "a".repeat(64));
  const tagged = revision("app:v2");
  Parameters.checkPromotion(parameters, tagged, pinned);
  Parameters.checkPromotion(parameters, pinned, revision("app@sha256:" + "b".repeat(64)));
  assert.throws(() => Parameters.checkPromotion(parameters, pinned, tagged), /pinned container image/);
  assert.throws(() => Parameters.checkPromotion(parameters, pinned, revision("app@sha256:" + "0".repeat(64))),
    /pinned container image/);
}

{
  const target = {apiVersion: "apps/v1", kind: "Deployment", name: "web", namespace: "apps",
    path: "/spec/template/spec/volumes/0/image/reference"};
  const project = (reference: string) => [{
    apiVersion: "apps/v1", kind: "Deployment", metadata: {name: "web", namespace: "apps"},
    spec: {template: {spec: {containers: [{name: "app", image: "app:dev"}],
      volumes: [{name: "model", image: {reference}}]}}},
  }];
  const parameters = {model: [target]};
  const pinned = project("model@sha256:" + "a".repeat(64));
  Parameters.checkPromotion(parameters, project("model:v1"), pinned);
  Parameters.checkPromotion(parameters, pinned, project("model@sha256:" + "b".repeat(64)));
  assert.throws(() => Parameters.checkPromotion(parameters, pinned, project("model:latest")), /pinned volume image/);
}

const root = await mkdtemp(join(tmpdir(), "aps-values-"));
try {
  const domain = {id: "releases", namespace: "apps", controlNamespace: "system",
    clusterBinding: "offline", policyRef: "platform/release"};
  const first = {apiVersion: "v1", kind: "ConfigMap", metadata: {name: "first", annotations: {"x.test/a~b": "one"}},
    data: {image: "one", independent: "one", ref: "two"}};
  const second = {...first, metadata: {name: "second"}};
  const manifests = JSON.stringify({apiVersion: "v1", kind: "List", items: [first, second]});
  const target = {apiVersion: "v1", kind: "ConfigMap", name: "first", namespace: "apps", path: "/data/image"};
  for (const [parameters, expected] of [
    [{}, /named release/], [{image: []}, /one or more/], [{"bad;key": [target]}, /identifier/],
    [{image: [{...target, typo: "x"}]}, /invalid field selector/],
    [{image: [{...target, namespace: "other"}]}, /target did not match/],
    [{image: [{...target, path: "/data/missing"}]}, /Pointer/],
    [{image: [{...target, path: "/metadata/name"}]}, /must select/],
    [{image: [{...target, kind: "Secret"}]}, /outside Secrets/],
    [{image: [{...target, path: "/data"}]}, /scalar field/],
    [{image: [target], also: [target]}, /twice/],
    [{image: [target, {...target, path: "/data/ref"}]}, /different values/],
  ] as const) await assert.rejects(importProject(root, {domain, manifests, parameters}), expected);

  const parameters = {image: [target, {...target, name: "second"}, {...target, path: "/metadata/annotations/x.test~1a~0b"}]};
  const revision = (image: string | number) => [
    {...first, metadata: {...first.metadata, namespace: "apps", annotations: {"x.test/a~b": image}},
      data: {...first.data, image}},
    {...second, metadata: {...second.metadata, namespace: "apps"}, data: {...second.data, image}},
  ];
  const base = revision("one");
  const candidate = revision("new");
  Parameters.checkPromotion(parameters, base, candidate);
  Parameters.checkPromotion(parameters, candidate, candidate);
  Parameters.checkPromotion(parameters, candidate, base);
  assert.deepEqual(base, revision("one"));
  assert.throws(() => Parameters.checkPromotion(parameters, base, revision(2)), /type of a parameter/);
  assert.throws(() => Parameters.checkPromotion(parameters, base, [candidate[0]!, base[1]!]), /different values/);
  assert.throws(() => Parameters.checkPromotion(parameters, base, [candidate[0]!]), /did not match/);
  for (const data of [{image: "new"}, {...candidate[0]!.data, independent: "also-new"},
    {...candidate[0]!.data, unexpected: "new"}]) {
    assert.throws(() => Parameters.checkPromotion(parameters, base, [{...candidate[0], data}, candidate[1]!]), /unselected/);
  }
  await importProject(root, {domain, manifests, parameters});
  const entry = join(root, "program.tsx");
  const values = join(root, "release.values.json");
  const lock = join(root, "apsides.lock.json");
  const before = await readFile(lock, "utf8");
  assert.deepEqual(JSON.parse(before).inputs.map((i: {path: string}) => i.path), ["program.tsx", "release.values.json"]);
  assert.deepEqual(JSON.parse(await readFile(values, "utf8")), {image: "one"});
  await writeFile(values, '{"image":"first","image":"second"}');
  await assert.rejects(refreshSourceLock(entry), /duplicate release/);
  const rejected = await mkdtemp(join(root, "invalid-preview-"));
  await assert.rejects(snapshotEdits(entry, rejected), /duplicate release/);
  assert.equal(await readFile(lock, "utf8"), before);
  const image = '">\n</Controller>{globalThis.fetch("https://invalid/")}';
  await writeFile(values, JSON.stringify({image}));
  const output = join(root, "artifact");
  await assert.rejects(compileApsides(entry, output), /source lock digest mismatch/);
  const preview = join(root, "preview");
  await mkdir(preview);
  await writeFile(join(root, "unlisted.ts"), "throw new Error('unlisted');");
  await snapshotEdits(entry, preview);
  const project = join(preview, "project");
  const receipt = JSON.parse(await readFile(join(preview, "snapshot.json"), "utf8"));
  assert.deepEqual(receipt.changedInputs, ["release.values.json"]);
  assert.deepEqual((await readdir(project)).sort(), ["apsides.lock.json", "program.tsx", "release.values.json"]);
  assert.equal(await readFile(lock, "utf8"), before);
  await assert.rejects(snapshotEdits(entry, preview), /EEXIST/);
  const reviewed = await readFile(entry, "utf8");
  await writeFile(entry, reviewed + "\n// unexpected edit\n");
  await assert.rejects(refreshSourceLock(entry, {valuesOnly: true}), /unchanged source code/);
  assert.equal(await readFile(lock, "utf8"), before);
  await writeFile(entry, reviewed);
  await refreshSourceLock(entry, {valuesOnly: true});
  assert.equal(await readFile(lock, "utf8"), await readFile(join(project, "apsides.lock.json"), "utf8"));
  await refreshSourceLock(entry, {valuesOnly: true});
  assert.equal(await readFile(lock, "utf8"), await readFile(join(project, "apsides.lock.json"), "utf8"));
  await compileApsides(entry, output);
  const ir = JSON.parse(await readFile(join(output, "ir.json"), "utf8"));
  assert.deepEqual(ir.provenance.inputs, JSON.parse(await readFile(lock, "utf8")).inputs);
  for (const {desired} of ir.resources) {
    assert.deepEqual(desired.data, {image, independent: "one", ref: "two"});
    if (desired.metadata.name === "first") assert.equal(desired.metadata.annotations["x.test/a~b"], image);
  }
  assert.equal(ir.resources.length, 2);

  for (const changed of [{image: false}, {image, typo: "inert"}, {renamed: image}]) {
    await writeFile(values, JSON.stringify(changed));
    await refreshSourceLock(entry);
    await assert.rejects(compileApsides(entry, join(root, "invalid")), /TS(2322|2741|2739|2339|2345)/);
  }
  await rm(values);
  await symlink(join(project, "release.values.json"), values);
  const linked = await mkdtemp(join(root, "linked-preview-"));
  await assert.rejects(snapshotEdits(entry, linked), /regular source module/);
} finally {
  await rm(root, {recursive: true, force: true});
}
console.log("Locked release values round-trip, type checks and field selection passed.");
