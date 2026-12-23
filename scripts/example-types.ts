import { createHash } from "node:crypto";
import { lstat, mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fetchTypes, generateCrdTypes } from "../packages/compiler/src/crds.ts";

/** Share the pinned CRDs across the three scenarios. Re-running offline is OK. */
const base = "https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases";
const root = join(import.meta.dir, "../examples/cnpg");
const digest = (text: string) => createHash("sha256").update(text).digest("hex");

async function generate(kind: string, module: string, directories: string[]) {
  let generated: string | undefined;
  const raw = await readFile(join(root, "../../work/examples-api", kind.toLowerCase() + "s.yaml"), "utf8")
    .catch(error => {
      if (error.code !== "ENOENT") throw error;
    });
  for (const directory of directories) {
    const project = join(root, directory);
    const lock = JSON.parse(await readFile(join(project, "apsides.lock.json"), "utf8"));
    const path = `.aps/crds/${module}.ts`;
    const target = join(project, path);
    const expected = lock.inputs.find((input: {path: string}) => input.path === path)?.sha256;
    if (!expected) throw new Error(`missing source pin for ${path}`);
    const exists = await lstat(target).catch(error => {
      if (error.code !== "ENOENT") throw error;
    });
    if (exists) {
      if (!exists.isFile()) throw new Error(`invalid generated file ${target}`);
      const text = await readFile(target, "utf8");
      if (digest(text) === expected) {
        generated = text;
        continue;
      }
    }
    if (!generated && raw !== undefined) {
      generated = await generateCrdTypes(raw, kind, "v1");
      if (digest(generated) !== expected) throw new Error(`cached ${kind} differs from ${directory}/apsides.lock.json`);
    }
    if (generated && !exists) {
      await mkdir(dirname(target), { recursive: true });
      await writeFile(target, generated, { flag: "wx" });
    } else {
      await fetchTypes(`${base}/postgresql.cnpg.io_${kind.toLowerCase()}s.yaml`, kind, target, "v1");
      generated = await readFile(target, "utf8");
    }
    if (digest(generated) !== expected) throw new Error(`generated ${kind} differs from ${directory}/apsides.lock.json`);
  }
}

await generate("Cluster", "cnpg", [".", "initial", "cleanup"]);
await generate("Backup", "backup", ["cleanup"]);
