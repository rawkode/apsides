import { canonicalString } from "./fixtures.ts";
import { isValues, parseValues } from "./values.ts";
import { createHash } from "node:crypto";
import { lstat, mkdtemp, readFile, realpath, rename, rm, writeFile } from "node:fs/promises";
import { dirname, join, posix, relative, resolve, sep } from "node:path";

const sha256 = (value: Uint8Array): string => createHash("sha256").update(value).digest("hex");
const order = (left: string, right: string): number => left < right ? -1 : left > right ? 1 : 0;
const sourceModule = (path: string) => /\.(ts|tsx|js|mjs)$/.test(path) || isValues(path);

export const SOURCE_LOCK_SCHEMA = "apsides.dev/source-lock/v1";
export const MAX_MODULES = 128;
export const MAX_MODULE_BYTES = 1024 * 1024;
interface SourceLock {
  schemaVersion: typeof SOURCE_LOCK_SCHEMA;
  entry: string;
  inputs: { path: string; sha256: string }[];
}

export const parseCanonicalLock = (text: string): SourceLock => {
  const value = JSON.parse(text) as Record<string, unknown>;
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("source lock must be an object");
  if (canonicalPretty(value) !== text) throw new Error("source lock must be canonical JSON; duplicate, unordered, or unknown formatting is unsupported");
  if (value.schemaVersion !== SOURCE_LOCK_SCHEMA || typeof value.entry !== "string" || !Array.isArray(value.inputs)) throw new Error("unsupported source lock");
  if (Object.keys(value).sort(order).join(",") !== "entry,inputs,schemaVersion") throw new Error("source lock contains unknown fields");
  const seen = new Set<string>();
  const inputs = value.inputs.map((raw, index) => {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new Error(`source lock input ${index} must be an object`);
    const item = raw as Record<string, unknown>;
    if (Object.keys(item).sort(order).join(",") !== "path,sha256" || typeof item.path !== "string" || typeof item.sha256 !== "string" || !/^[0-9a-f]{64}$/.test(item.sha256)) throw new Error(`invalid source lock input ${index}`);
    const path = normalizeLogical(item.path, `source lock input ${index}`);
    if (!sourceModule(path)) throw new Error(`unsupported source module extension: ${path}`);
    if (seen.has(path)) throw new Error(`duplicate source lock input: ${path}`); seen.add(path);
    return { path, sha256: item.sha256 };
  });
  if (inputs.length === 0 || inputs.length > MAX_MODULES) throw new Error(`source lock must contain 1..${MAX_MODULES} inputs`);
  const sorted = [...inputs].sort((a,b) => order(a.path,b.path));
  if (canonicalString(inputs) !== canonicalString(sorted)) throw new Error("source lock inputs must be sorted by path");
  return { schemaVersion: SOURCE_LOCK_SCHEMA, entry: normalizeLogical(value.entry, "source lock entry"), inputs };
};

export const normalizeLogical = (value: string, context: string): string => {
  if (!value || value.startsWith("/") || value.includes("\\") || value.includes("?") || value.includes("#")) throw new Error(`${context} must be a normalized relative path`);
  const normalized = posix.normalize(value);
  if (normalized !== value || normalized === ".." || normalized.startsWith("../") || normalized.split("/").includes(".")) throw new Error(`${context} must be a normalized relative path`);
  return normalized;
};

const canonicalPretty = (value: unknown): string => { return `${JSON.stringify(JSON.parse(canonicalString(value)), null, 2)}\n`; };

/** Record an explicit source closure; dependency discovery never silently expands it. */
export const writeSourceLock = async (entryFile: string, moduleFiles: readonly string[] = []): Promise<string> => {
  const entry = await realpath(entryFile);
  if (!/\.tsx?$/.test(entry)) throw new Error(`expected a .tsx program or .ts policy entry: ${entryFile}`);
  const root = dirname(entry);
  const files = [entry, ...moduleFiles.map(file => resolve(file))];
  const unique = [...new Set(files)];
  if (unique.length > MAX_MODULES) throw new Error("too many source modules");
  const inputs = await Promise.all(unique.map(async file => {
    if (file !== root && !file.startsWith(`${root}${sep}`)) throw new Error(`source module is outside entry directory: ${file}`);
    const stat = await lstat(file);
    if (!stat.isFile() || stat.size > MAX_MODULE_BYTES || await realpath(file) !== file) {
      throw new Error(`expected a regular source module within 1 MiB: ${file}`);
    }
    const logical = posix.normalize(relative(root, file).split(sep).join("/"));
    if (!logical || logical.startsWith("../") || !sourceModule(logical)) throw new Error(`unsupported source module: ${file}`);
    const bytes = await readFile(file);
    if (isValues(logical)) parseValues(new TextDecoder("utf-8", {fatal: true}).decode(bytes));
    return { path: logical, sha256: sha256(bytes) };
  }));
  inputs.sort((a,b) => order(a.path,b.path));
  const lock = { entry: relative(root, entry).split(sep).join("/"), inputs, schemaVersion: SOURCE_LOCK_SCHEMA };
  const path = resolve(root, "apsides.lock.json");
  const text = canonicalPretty(lock);
  parseCanonicalLock(text);
  const temp = await mkdtemp(join(root, ".aps-lock-"));
  try {
    const existing = await lstat(path).catch(error => {
      if (error.code !== "ENOENT") throw error;
    });
    if (existing && !existing.isFile()) throw new Error("source lock must be a regular file");
    const pending = join(temp, "apsides.lock.json");
    await writeFile(pending, text, {flag: "wx"});
    await rename(pending, path);
  } finally {
    await rm(temp, {recursive: true, force: true});
  }
  return path;
};

/** Explicitly re-hash only the module list the author previously reviewed. */
export async function refreshSourceLock(entryFile: string): Promise<string> {
  const entry = await realpath(entryFile);
  const root = dirname(entry);
  const path = join(root, "apsides.lock.json");
  const info = await lstat(path);
  if (!info.isFile() || info.size > MAX_MODULE_BYTES) throw new Error("invalid source lock");
  const lock = parseCanonicalLock(await readFile(path, "utf8"));
  if (resolve(root, lock.entry) !== entry || !lock.inputs.some(item => item.path === lock.entry)) {
    throw new Error("source lock entry mismatch");
  }
  return writeSourceLock(entry, lock.inputs.map(item => resolve(root, item.path)));
}

if (import.meta.main) {
  const [entry, ...modules] = process.argv.slice(2);
  if (!entry) {
    console.error("usage: source-lock.ts ENTRY [MODULE ...]");
    process.exitCode = 2;
  } else {
    try {
      console.log(modules.length === 1 && modules[0] === "--refresh"
        ? await refreshSourceLock(entry) : await writeSourceLock(resolve(entry), modules.map(value => resolve(value))));
    } catch {
      console.error("apsides: source lock generation failed");
      process.exitCode = 1;
    }
  }
}
