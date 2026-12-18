import type { HandlerEvent } from "@apsides/kubernetes/handler";
import { choice, type Data, parse, write } from "./data.ts";

function toggle(raw: string): string {
  const value = choice("on", "off", "true", "false")(raw.trim().toLowerCase());
  return String(value === "on" || value === "true");
}

// Never include a publication timestamp, event id or revision in these
// keys. Only the effective values belong in the Pod template revision.
export function decide(data: Data): Data {
  const settings = parse(data, {
    schemaVersion: choice("1"),
    source: choice("settings"),
    checkout: toggle,
    recommendations: toggle,
  });
  return {
    FLAGS_SCHEMA: "1",
    FEATURE_CHECKOUT: settings.checkout,
    FEATURE_RECOMMENDATIONS: settings.recommendations,
  };
}

export function handle(event: HandlerEvent<"config-input">) {
  write("config-result", decide(event.inputs["config-input"].data));
}
