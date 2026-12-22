import { resolve } from "node:path";
import { tmpdir } from "node:os";

// Deno needs a cache location even for an offline check or stdin program.
// A runner's numeric UID need not resolve to an account or a home directory.
export const executionEnvironment = Object.freeze({
  TZ: "UTC",
  LANG: "C",
  LC_ALL: "C",
});
export const cachePolicy = Object.freeze({
  variable: "DENO_DIR",
  lifetime: "per-process",
  shared: false,
});
export const MAX_OUTPUT_BYTES = 8 * 1024 * 1024;

type Output = { stdout: string; stderr: string };

/** Run one pinned compiler tool with a private cache and no inherited environment. */
export async function runDeno(
  executable: string,
  args: string[],
  input: string,
  timeoutMs = 30_000,
): Promise<Output> {
  const cache = await Deno.makeTempDir({
    dir: resolve(tmpdir()),
    prefix: "apsides-deno-",
  });
  try {
    const child = new Deno.Command(executable, {
      args,
      cwd: "/", // Preserve file:///$deno$stdin.mts regardless of the temporary path.
      clearEnv: true,
      env: { ...executionEnvironment, [cachePolicy.variable]: cache },
      stdin: "piped",
      stdout: "piped",
      stderr: "piped",
    }).spawn();
    let failure: Error | undefined;
    const stop = (reason: unknown) => {
      if (failure) return;
      failure = reason instanceof Error
        ? reason
        : new Error("Deno subprocess failed");
      try {
        child.kill("SIGKILL");
      } catch {
        // The child can have exited before a pipe error reaches the parent.
      }
    };
    const write = async () => {
      const writer = child.stdin.getWriter();
      try {
        if (input) await writer.write(new TextEncoder().encode(input));
        await writer.close();
      } finally {
        writer.releaseLock();
      }
    };
    let size = 0;
    const read = async (
      stream: ReadableStream<Uint8Array>,
    ): Promise<string> => {
      const chunks: Uint8Array[] = [];
      for await (const chunk of stream) {
        size += chunk.byteLength;
        if (size > MAX_OUTPUT_BYTES) {
          stop(new Error("Deno output exceeded 8 MiB"));
        }
        if (!failure) chunks.push(chunk);
      }
      return Buffer.concat(chunks).toString("utf8");
    };
    const timer = setTimeout(
      () => stop(new Error("Deno subprocess timed out")),
      timeoutMs,
    );
    try {
      // A failed stdin write can arrive before exit. Reap the child and drain
      // both pipes before removing a cache it may still be using.
      const [status, , stdout, stderr] = await Promise.all([
        child.status.catch(stop),
        write().catch(stop),
        read(child.stdout).catch(stop),
        read(child.stderr).catch(stop),
      ]);
      if (failure) throw failure;
      if (!status || typeof stdout !== "string" || typeof stderr !== "string") {
        throw new Error("Deno pipe failed");
      }
      if (!status.success) {
        throw new Error(
          `deno failed (${status.code}): ${stderr.trim() || stdout.trim()}`,
        );
      }
      return { stdout, stderr };
    } finally {
      clearTimeout(timer);
    }
  } finally {
    await Deno.remove(cache, { recursive: true });
  }
}
