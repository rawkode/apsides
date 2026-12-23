import { writeSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const executionEnvironment = Object.freeze({
  TZ: "UTC",
  LANG: "C",
  LC_ALL: "C",
});
export const cachePolicy = Object.freeze({
  variable: "BUN_INSTALL_CACHE_DIR",
  lifetime: "per-process",
  shared: false,
});
export const MAX_OUTPUT_BYTES = 8 * 1024 * 1024;

/** Preserve the byte offset across short writes to a pipe or Bun subprocess
 * socket. Bun 1.5 can repeat the first chunk of a large Bun.stdout write. */
export async function writeOutput(text: string): Promise<void> {
  const data = Buffer.from(text);
  let offset = 0;
  while (offset < data.length) {
    try {
      const size = writeSync(1, data, offset, data.length - offset);
      if (!size) throw new Error("output pipe closed");
      offset += size;
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code;
      if (code === "EINTR") continue;
      if (code !== "EAGAIN" && code !== "EWOULDBLOCK") throw error;
      await Bun.sleep(1);
    }
  }
}

type Output = { stdout: string; stderr: string };

/**
 * Only trusted tool entry points run in Bun. Author modules are data on stdin.
 * Don't resolve .env, packages, caches or preloads from the caller's project.
 */
export async function runBun(
  executable: string,
  args: string[],
  input: string,
  timeoutMs = 30_000,
): Promise<Output> {
  const cache = await mkdtemp(join(tmpdir(), "apsides-bun-"));
  try {
    const child = Bun.spawn([executable, "--no-env-file", "--no-install", ...args], {
      cwd: "/",
      env: { ...executionEnvironment, [cachePolicy.variable]: cache, BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0" },
      stdin: new Blob([input]),
      stdout: "pipe",
      stderr: "pipe",
    });
    let size = 0;
    let failure: Error | undefined;
    const stop = (reason: unknown) => {
      if (failure) return;
      failure = reason instanceof Error ? reason : new Error("Bun subprocess failed");
      child.kill("SIGKILL");
    };
    const read = async (stream: ReadableStream<Uint8Array>) => {
      const chunks: Uint8Array[] = [];
      for await (const chunk of stream) {
        size += chunk.byteLength;
        if (size > MAX_OUTPUT_BYTES) stop(new Error("Bun output exceeded 8 MiB"));
        if (!failure) chunks.push(chunk);
      }
      return Buffer.concat(chunks).toString();
    };
    const timer = setTimeout(() => stop(new Error("Bun subprocess timed out")), timeoutMs);
    try {
      // Reap and drain both pipes before removing the private cache.
      const [status, stdout, stderr] = await Promise.all([
        child.exited.catch(stop), read(child.stdout).catch(stop), read(child.stderr).catch(stop),
      ]);
      if (failure) throw failure;
      if (typeof stdout !== "string" || typeof stderr !== "string") throw new Error("Bun pipe failed");
      if (status !== 0) throw new Error(`bun failed (${status}): ${stderr.trim() || stdout.trim()}`);
      return { stdout, stderr };
    } finally {
      clearTimeout(timer);
    }
  } finally {
    await rm(cache, { recursive: true, force: true });
  }
}
