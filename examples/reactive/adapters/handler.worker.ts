// This worker has no filesystem, network, env or subprocess permissions.
// It loads only the single locally compiled handler supplied by the lab.
// Deno provides a separate test boundary from the production V8 runtime.
import type { HandlerEvent } from "@apsides/kubernetes/handler";
import type { Data } from "../handlers/data.ts";

interface Work {
  id: string;
  invocation: string;
  code: string;
  input: Data;
}

const channel = self as unknown as {
  onmessage: (e: MessageEvent<Work>) => void;
  postMessage: (reply: Data | null) => void;
};

channel.onmessage = async ({ data: { id, invocation, code, input } }) => {
  const writes: Record<string, string> = Object.create(null);
  const source = id + "-input";
  let size = 0;
  try {
    for (const name of ["read", "write", "net", "run", "env"] as const) {
      if ((await Deno.permissions.query({ name })).state === "granted") throw new Error("privileged worker");
    }
    const api = Object.freeze({
      writeOutput(output: string, key: string, value: string) {
        if (
          output !== id + "-result" || !/^[a-zA-Z0-9_.-]{1,128}$/.test(key) ||
          Object.hasOwn(writes, key) || typeof value !== "string" || !/^[ -~]{1,128}$/.test(value)
        ) {
          throw new Error("invalid output");
        }
        size += key.length + value.length;
        if (size > 16_384) throw new Error("oversize output");
        writes[key] = value;
      },
    });
    Object.defineProperty(globalThis, "apsides", { value: api });
    const module = await import("data:text/javascript," + encodeURIComponent(code));
    const event: HandlerEvent = {
      id: invocation,
      inputs: { [source]: { data: Object.freeze(input) } },
      trigger: { input: source, kind: "input-changed" },
    };
    await module.handle(event);
    channel.postMessage(writes);
  } catch {
    channel.postMessage(null);
  }
};
