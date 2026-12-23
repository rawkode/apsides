/** Bind only explicitly selected scalars. Manifest data always stays quoted. */
import { isReleaseValue, validParameter, type ReleaseValue } from "./values.ts";

export class InputError extends Error {}

type Fields = Record<string, unknown>;
const object = (v: unknown): v is Fields => v !== null && typeof v === "object" && !Array.isArray(v);
const identity = (apiVersion: unknown, kind: unknown, metadata: Fields) =>
  JSON.stringify([apiVersion, kind, metadata.namespace, metadata.name]);
const pointer = (key: string) => "/" + key.replaceAll("~", "~0").replaceAll("/", "~1");

export class Parameters {
  readonly #targets = new Map<string, Map<string, string>>();
  readonly #values = new Map<string, ReleaseValue>();

  constructor(input: unknown) {
    if (input === undefined) return;
    if (!object(input) || !Object.keys(input).length) throw new InputError("expected named release parameters");
    for (const [key, targets] of Object.entries(input)) {
      if (!validParameter(key) || !Array.isArray(targets) || !targets.length) {
        throw new InputError("each parameter needs an identifier and one or more targets");
      }
      for (const target of targets) {
        if (!object(target) || !["apiVersion", "kind", "name", "path"].every(k => typeof target[k] === "string" && target[k]) ||
            (target.namespace !== undefined && (typeof target.namespace !== "string" || !target.namespace)) ||
            Object.keys(target).some(k => !["apiVersion", "kind", "namespace", "name", "path"].includes(k))) {
          throw new InputError(`invalid field selector for parameter ${key}`);
        }
        const {apiVersion, kind} = target;
        const path = target.path as string;
        if (!path.startsWith("/") || /^\/(apiVersion|kind)(\/|$)/.test(path) ||
            (/^\/metadata(\/|$)/.test(path) && !/^\/metadata\/(labels|annotations)\//.test(path)) ||
            (apiVersion === "v1" && kind === "Secret") || kind === "CustomResourceDefinition") {
          throw new InputError(`parameter ${key} must select a body field, label or annotation outside Secrets and CRDs`);
        }
        const id = identity(apiVersion, kind, target);
        const fields = this.#targets.get(id) ?? new Map<string, string>();
        if (fields.has(path)) throw new InputError("a field cannot be parameterized twice");
        fields.set(path, key);
        this.#targets.set(id, fields);
      }
    }
  }

  attributes(resource: Fields, props: Fields): string[] {
    const id = identity(resource.apiVersion, resource.kind, props.metadata as Fields);
    const targets = this.#targets.get(id);
    this.#targets.delete(id);

    // Build TSX structurally. Never replace text inside a YAML value,
    // including other occurrences of the exact same string or number.
    const literal = (value: unknown, path: string, indent: string): string => {
      const key = targets?.get(path);
      if (key !== undefined) {
        targets!.delete(path);
        if (!isReleaseValue(value)) throw new InputError(`expected a scalar field for parameter ${key}`);
        if (this.#values.has(key) && this.#values.get(key) !== value) {
          throw new InputError(`parameter ${key} selects different initial values`);
        }
        this.#values.set(key, value);
        return `releaseValues[${JSON.stringify(key)}]`;
      }
      if ((!object(value) && !Array.isArray(value)) || !Object.keys(value).length) return JSON.stringify(value);
      const array = Array.isArray(value);
      const lines = Object.entries(value).map(([field, child]) => {
        const prefix = array ? "" : JSON.stringify(field) + ": ";
        return indent + "  " + prefix + literal(child, path + pointer(field), indent + "  ");
      });
      return (array ? "[" : "{") + "\n" + lines.join(",\n") + "\n" + indent + (array ? "]" : "}");
    };
    const lines = Object.entries(props).map(([name, value]) => {
      if (!/^[a-zA-Z_][a-zA-Z0-9_]*$/.test(name)) throw new InputError("invalid TSX attribute name");
      return `      ${name}={${literal(value, pointer(name), "      ")}}`;
    });
    if (targets?.size) throw new InputError("parameter JSON Pointer did not match a field");
    return lines;
  }

  finish() {
    if (this.#targets.size) throw new InputError("parameter target did not match a rendered object");
    if (!this.#values.size) return;
    const values = Object.fromEntries(this.#values);
    const types = Object.entries(values).map(([key, value]) => `  readonly ${key}: ${typeof value};`);
    return {
      json: JSON.stringify(values, null, 2) + "\n",
      declarations: [
        "type ReleaseValues = {", ...types, "};",
        "const releaseValues: ReleaseValues & Record<Exclude<keyof typeof releaseInput, keyof ReleaseValues>, never> = releaseInput;",
      ],
    };
  }
}
