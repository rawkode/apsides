import assert from "node:assert/strict";
import { mkdtemp, readdir, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { runBun } from "./bun-child.ts";

const root = await mkdtemp(join(tmpdir(), "apsides-child-control-"));
const tool = process.execPath;
const script = (code: string) => ["-e", code];
const originals = new Map<string, string | undefined>();
function change(name: string, value: string | undefined) {
  if (!originals.has(name)) originals.set(name, process.env[name]);
  if (value === undefined) delete process.env[name];
  else process.env[name] = value;
}
async function clean() {
  assert.deepEqual(await readdir(root), [], "subprocess left a cache behind");
}

try {
  change("TMPDIR", root);
  change("BUN_INSTALL_CACHE_DIR", join(root, "caller-cache"));
  change("HOME", join(root, "caller-home"));
  change("XDG_CACHE_HOME", join(root, "caller-xdg"));
  change("APSIDES_CHILD_SENTINEL", "parent-only");
  const observe = async () => {
    const sample = await runBun(tool, script(`
      import { statSync } from "node:fs";
      const path = process.env.BUN_INSTALL_CACHE_DIR;
      const mode = statSync(path).mode;
      const env = ["TZ", "LC_ALL", "LANG", "HOME", "XDG_CACHE_HOME", "APSIDES_CHILD_SENTINEL"];
      console.log(JSON.stringify({ path, mode, env: env.map(k => process.env[k]), cwd: process.cwd() }));
    `), "");
    const data = JSON.parse(sample.stdout);
    assert.ok(isAbsolute(data.path));
    assert.ok(data.path.startsWith(join(root, "apsides-bun-")));
    assert.equal(data.mode & 0o777, 0o700);
    assert.deepEqual(data.env, ["UTC", "C", "C", null, null, null]);
    assert.equal(data.cwd, "/");
    await assert.rejects(stat(data.path), { code: "ENOENT" });
    return data.path;
  };
  const pair = await Promise.all([observe(), observe()]);
  assert.notEqual(pair[0], pair[1]);
  await clean();

  await assert.rejects(runBun(join(root, "absent"), [], ""), { code: "ENOENT" });
  await clean();
  await assert.rejects(runBun(tool, script("process.exit(7)"), ""), /failed \(7\)/);
  await clean();
  await assert.rejects(runBun(tool, script("setInterval(() => {}, 1000)"), "", 100), /timed out/);
  await clean();
  const overflow = 'console.log("a".repeat(4194304));console.error("b".repeat(4194304));';
  await assert.rejects(runBun(tool, script(overflow), ""), /output exceeded/);
  await clean();
  await assert.rejects(
    runBun(tool, script("process.stdin.destroy(); process.exit(1)"), "x".repeat(4 * 1024 * 1024)),
    /EPIPE|ECONNRESET|EPERM|failed \(1\)/,
  );
  await clean();

  change("HOME", undefined);
  change("BUN_INSTALL_CACHE_DIR", undefined);
  change("XDG_CACHE_HOME", undefined);
  const result = await runBun(tool, script("console.log((await Bun.stdin.text()).length)"), "x".repeat(4 * 1024 * 1024));
  assert.equal(result.stdout.trim(), String(4 * 1024 * 1024));
  await clean();
  const message = JSON.stringify(Array.from({length: 60_000}, (_, n) => [n, "π", "☸"]));
  const output = await runBun(tool, script(`
    import { writeOutput } from ${JSON.stringify(join(import.meta.dir, "bun-child.ts"))};
    await writeOutput(await Bun.stdin.text());
  `), message);
  assert.equal(output.stdout, message, "a large response must cross the pipe byte for byte");
  await clean();
  console.log("Bun child environment, identity, budgets and cleanup passed.");
} finally {
  for (const [key, value] of originals) change(key, value);
  await rm(root, { recursive: true });
}
