import { parseAst } from "rolldown/parseAst";

/**
 * A release job edits data, never a module containing executable code.
 * Keep the vocabulary identical in the lock writer, compiler and importer.
 */
export type ReleaseValue = boolean | number | string;
export const isReleaseValue = (value: unknown): value is ReleaseValue =>
  typeof value === "string" || typeof value === "boolean" || Number.isSafeInteger(value);
export const validParameter = (key: string) =>
  /^[a-zA-Z][a-zA-Z0-9_]*$/.test(key) && key !== "constructor" && key !== "prototype";
export const isValues = (path: string) => path.endsWith(".values.json");

export function parseValues(text: string): Record<string, ReleaseValue> {
  let values: unknown;
  try {
    values = JSON.parse(text);
  } catch {
    throw new Error("expected valid JSON in a .values.json input");
  }
  if (!values || typeof values !== "object" || Array.isArray(values) ||
      !Object.entries(values).every(([key, value]) => validParameter(key) && isReleaseValue(value))) {
    throw new Error("release values require named strings, booleans or safe integers");
  }
  // JSON.parse keeps the last duplicate. Compare with the actual number of
  // properties in the source, including names written with Unicode escapes.
  const source = `export default ${text}`;
  const tree = parseAst(source, {lang: "js", sourceType: "module"});
  type Property = {value: {start: number; end: number}};
  const entry = tree.body[0] as {declaration?: {properties?: Property[]}};
  const fields = entry.declaration?.properties;
  if (fields?.length !== Object.keys(values).length) {
    throw new Error("duplicate release value name");
  }
  // A fraction can round to an integer, or an exponent can underflow to
  // zero, before Number.isSafeInteger sees it. Check the token as written.
  for (const {value} of fields) {
    const token = source.slice(value.start, value.end);
    if (/^[-0-9]/.test(token) && !/^-?[0-9]+$/.test(token)) {
      throw new Error("write integer release values without a fraction or exponent");
    }
  }
  return values as Record<string, ReleaseValue>;
}
