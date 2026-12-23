// Bun runs only this trusted driver. Each guest bundle gets its own WebAssembly
// instance without a module loader, process, network, filesystem or host API.
import variant from "@jitl/quickjs-wasmfile-release-sync";
import { newQuickJSWASMModuleFromVariant, shouldInterruptAfterDeadline } from "quickjs-emscripten-core";
import type { HandlerEvent } from "@apsides/kubernetes/handler";
import type { Data } from "../handlers/data.ts";

interface Work {
  id: string;
  invocation: string;
  code: string;
  input: Data;
}

const channel = globalThis as unknown as {
  onmessage: (e: MessageEvent<Work>) => void;
  postMessage: (reply: Data | null) => void;
};

async function execute({ id, invocation, code, input }: Work): Promise<Data> {
  const vm = await newQuickJSWASMModuleFromVariant(variant);
  using runtime = vm.newRuntime({
    memoryLimitBytes: 8 * 1024 * 1024,
    maxStackSizeBytes: 512 * 1024,
    interruptHandler: shouldInterruptAfterDeadline(Date.now() + 1000),
  });
  using context = runtime.newContext();
  const source = id + "-input";
  const event: HandlerEvent = {
    id: invocation,
    inputs: { [source]: { data: input } },
    trigger: { input: source, kind: "input-changed" },
  };
  // Keep the output buffer private in a closure inside the guest. The only
  // value copied out is a JSON string, after the handler has succeeded.
  using collect = context.unwrapResult(context.evalCode(`(() => {
    const writes = Object.create(null);
    const outputId = ${JSON.stringify(id + "-result")};
    let size = 0;
    const api = Object.freeze({
      writeOutput(output, key, value) {
        if (output !== outputId || typeof key !== "string" || !/^[a-zA-Z0-9_.-]{1,128}$/.test(key) ||
            Object.hasOwn(writes, key) || typeof value !== "string" || !/^[ -~]{1,128}$/.test(value)) {
          throw new Error("invalid output");
        }
        size += key.length + value.length;
        if (size > 16384) throw new Error("oversize output");
        writes[key] = value;
      },
    });
    Object.defineProperty(globalThis, "apsides", { value: api });
    return () => JSON.stringify(writes);
  })()`));
  using data = context.unwrapResult(context.evalCode(`JSON.parse(${JSON.stringify(JSON.stringify(event))})`));
  using module = context.unwrapResult(context.evalCode(code, "handler.mjs", { type: "module" }));
  using handle = context.getProp(module, "handle");
  using result = context.unwrapResult(context.callFunction(handle, context.undefined, data));
  while (runtime.hasPendingJob()) context.unwrapResult(runtime.executePendingJobs());
  const state = context.getPromiseState(result);
  if (state.type !== "fulfilled") {
    if (state.type === "rejected") state.error.dispose();
    throw new Error("handler did not complete");
  }
  if (!state.notAPromise) state.value.dispose();
  using output = context.unwrapResult(context.callFunction(collect, context.undefined));
  return JSON.parse(context.getString(output));
}

channel.onmessage = async ({ data }) => {
  try {
    channel.postMessage(await execute(data));
  } catch {
    channel.postMessage(null);
  }
};
