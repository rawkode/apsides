import assert from "node:assert/strict";
import { isAbsolute, join } from "node:path";
import { runDeno } from "./deno-child.ts";

const root = await Deno.makeTempDir({ prefix: "apsides-child-control-" });
const tool = Deno.execPath();
const script = (
  ...args: string[]
) => ["eval", "--no-config", "--no-lock", ...args];
const originals = new Map<string, string | undefined>();
function change(name: string, value: string | undefined) {
  if (!originals.has(name)) originals.set(name, Deno.env.get(name));
  if (value === undefined) Deno.env.delete(name);
  else Deno.env.set(name, value);
}
async function clean() {
  for await (const _ of Deno.readDir(root)) {
    assert.fail("subprocess left a cache behind");
  }
}

try {
  change("TMPDIR", root);
  change("DENO_DIR", join(root, "caller-cache"));
  change("HOME", join(root, "caller-home"));
  change("XDG_CACHE_HOME", join(root, "caller-xdg"));
  change("APSIDES_CHILD_SENTINEL", "parent-only");
  const observe = async () => {
    const sample = await runDeno(
      tool,
      script(`
      const path = Deno.env.get("DENO_DIR");
      const mode = (await Deno.stat(path)).mode;
      const env = ["TZ", "LC_ALL", "LANG", "HOME", "XDG_CACHE_HOME", "APSIDES_CHILD_SENTINEL"];
      console.log(JSON.stringify({ path, mode, env: env.map(k => Deno.env.get(k)), cwd: Deno.cwd() }));
    `),
      "",
    );
    const data = JSON.parse(sample.stdout);
    assert.ok(isAbsolute(data.path));
    assert.ok(data.path.startsWith(join(root, "apsides-deno-")));
    assert.equal(data.mode & 0o777, 0o700);
    assert.deepEqual(data.env, ["UTC", "C", "C", null, null, null]);
    assert.equal(data.cwd, "/");
    await assert.rejects(Deno.stat(data.path), Deno.errors.NotFound);
    return data.path;
  };
  const pair = await Promise.all([observe(), observe()]);
  assert.notEqual(pair[0], pair[1]);
  await clean();

  await assert.rejects(
    runDeno(join(root, "absent"), [], ""),
    Deno.errors.NotFound,
  );
  await clean();
  await assert.rejects(
    runDeno(tool, script("Deno.exit(7)"), ""),
    /failed \(7\)/,
  );
  await clean();
  await assert.rejects(
    runDeno(tool, script("setInterval(() => {}, 1000)"), "", 100),
    /timed out/,
  );
  await clean();
  const overflow =
    'console.log("a".repeat(4194304));console.error("b".repeat(4194304));';
  await assert.rejects(runDeno(tool, script(overflow), ""), /output exceeded/);
  await clean();
  // The child closes its input while the writer is blocked on a full pipe.
  await assert.rejects(
    runDeno(
      tool,
      script("Deno.stdin.close(); Deno.exit(0)"),
      "x".repeat(4 * 1024 * 1024),
    ),
    (error: unknown) =>
      error instanceof Deno.errors.BrokenPipe ||
      error instanceof Deno.errors.ConnectionReset,
  );
  await clean();

  change("HOME", undefined);
  change("DENO_DIR", undefined);
  change("XDG_CACHE_HOME", undefined);
  const result = await runDeno(
    tool,
    [
      "run",
      "--no-config",
      "--no-lock",
      "--deny-env",
      "--deny-read",
      "--deny-write",
      "-",
    ],
    'console.log(import.meta.url, (await Deno.permissions.query({ name: "env" })).state)',
  );
  assert.equal(result.stdout.trim(), "file:///$deno$stdin.mts denied");
  await clean();
  console.log("Deno child environment, identity, budgets and cleanup passed.");
} finally {
  for (const [key, value] of originals) change(key, value);
  await Deno.remove(root, { recursive: true });
}
