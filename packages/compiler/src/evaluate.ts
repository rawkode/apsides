import variant from "@jitl/quickjs-wasmfile-release-sync";
import { newQuickJSWASMModuleFromVariant } from "quickjs-emscripten-core";
import { writeOutput } from "./bun-child.ts";

export const isolation = Object.freeze({
  engine: "QuickJS-Wasm",
  version: "0.32.0",
  memoryLimitBytes: 128 * 1024 * 1024,
  maxStackSizeBytes: 512 * 1024,
  setupDeadlineMs: 15_000,
  deadlineMs: 10_000,
  hostCallbacks: false,
  moduleLoader: false,
});

/** A new WebAssembly instance and JS heap per evaluation, with no host bindings. */
export async function evaluate(source: string, setupCodeUnits: number): Promise<string> {
  if (!Number.isSafeInteger(setupCodeUnits) || setupCodeUnits <= 0 || setupCodeUnits >= source.length) {
    throw new Error("invalid isolated evaluator setup boundary");
  }
  const vm = await newQuickJSWASMModuleFromVariant(variant);
  const context = vm.newContext();
  try {
    context.runtime.setMemoryLimit(isolation.memoryLimitBytes);
    context.runtime.setMaxStackSize(isolation.maxStackSizeBytes);
    const run = (code: string, budget: number) => {
      const deadline = performance.now() + budget;
      context.runtime.setInterruptHandler(() => performance.now() >= deadline);
      const result = context.evalCode(code, "eval.js", {type: "global"});
      if (result.error) throw result.error.consume(error => context.dump(error));
      return result.value;
    };
    run(source.slice(0, setupCodeUnits), isolation.setupDeadlineMs).dispose();
    const payload = run(source.slice(setupCodeUnits), isolation.deadlineMs);
    try {
      if (context.typeof(payload) !== "string") throw new Error("expected a synchronous JSON payload");
      return context.getString(payload);
    } finally {
      payload.dispose();
    }
  } finally {
    context.dispose();
  }
}

if (import.meta.main) {
  try {
    const result = await evaluate(await Bun.stdin.text(), Number(process.argv[2]));
    await writeOutput(result);
  } catch (error) {
    // This is an internal pipe. The CLI suppresses untrusted diagnostics by default.
    const reason = error as { name?: string; message?: string };
    console.error(`isolated evaluation failed: ${reason?.name ?? "Error"}: ${reason?.message ?? "invalid payload"}`);
    process.exitCode = 1;
  }
}
