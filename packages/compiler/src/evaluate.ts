import variant from "@jitl/quickjs-wasmfile-release-sync";
import { newQuickJSWASMModuleFromVariant, shouldInterruptAfterDeadline } from "quickjs-emscripten-core";
import { writeOutput } from "./bun-child.ts";

export const isolation = Object.freeze({
  engine: "QuickJS-Wasm",
  version: "0.32.0",
  memoryLimitBytes: 128 * 1024 * 1024,
  maxStackSizeBytes: 512 * 1024,
  deadlineMs: 10_000,
  hostCallbacks: false,
  moduleLoader: false,
});

/** A new WebAssembly instance and JS heap per evaluation, with no host bindings. */
export async function evaluate(source: string): Promise<string> {
  const vm = await newQuickJSWASMModuleFromVariant(variant);
  const payload = vm.evalCode(source, {
    memoryLimitBytes: isolation.memoryLimitBytes,
    maxStackSizeBytes: isolation.maxStackSizeBytes,
    shouldInterrupt: shouldInterruptAfterDeadline(Date.now() + isolation.deadlineMs),
  });
  if (typeof payload !== "string") throw new Error("expected a synchronous JSON payload");
  return payload;
}

if (import.meta.main) {
  try {
    const result = await evaluate(await Bun.stdin.text());
    await writeOutput(result);
  } catch (error) {
    // This is an internal pipe. The CLI suppresses untrusted diagnostics by default.
    const reason = error as { name?: string; message?: string };
    console.error(`isolated evaluation failed: ${reason?.name ?? "Error"}: ${reason?.message ?? "invalid payload"}`);
    process.exitCode = 1;
  }
}
