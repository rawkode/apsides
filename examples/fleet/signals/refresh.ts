import type { HandlerEvent } from "@apsides/kubernetes/handler";

export function handle(event: HandlerEvent<"refresh-input">) {
  const input = event.inputs["refresh-input"].data;
  if (
    Object.keys(input).length !== 2 || input.schema !== "1" ||
    typeof input.digest !== "string" || !/^[0-9a-fA-F]{64}$/.test(input.digest)
  ) {
    throw new Error("invalid catalogue revision");
  }
  apsides.writeOutput("refresh-result", "digest", input.digest.toLowerCase());
}
