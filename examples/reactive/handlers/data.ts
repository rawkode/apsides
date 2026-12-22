import type { HandlerOutputId } from "@apsides/kubernetes/handler";

export type Data = Readonly<Record<string, string>>;
type Schema = Record<string, (value: string) => string | boolean | number>;
type Parsed<S extends Schema> = { readonly [K in keyof S]: ReturnType<S[K]> };

// The publisher writes a flat map of ASCII fields. Check the exact key
// set before decoding. Do not copy arbitrary data into a result or log.
export function parse<S extends Schema>(data: Data, schema: S): Parsed<S> {
  const fields = Object.entries(schema);
  if (Object.keys(data).length !== fields.length) throw new Error("unexpected input fields");
  return Object.fromEntries(fields.map(([key, decode]) => {
    const value = data[key];
    if (!Object.hasOwn(data, key) || typeof value !== "string" || !/^[ -~]{1,128}$/.test(value)) {
      throw new Error(`missing or invalid ${key}`);
    }
    return [key, decode(value)];
  })) as Parsed<S>;
}

export function choice<const T extends string>(...values: T[]) {
  return (value: string): T => {
    const match = values.find((option) => value === option);
    if (match === undefined) throw new Error("unrecognized choice");
    return match;
  };
}

export function integer(min: number, max: number) {
  return (value: string) => {
    const n = Number(value);
    if (!/^(0|[1-9][0-9]*)$/.test(value) || !Number.isSafeInteger(n) || n < min || n > max) {
      throw new Error("invalid bounded integer");
    }
    return n;
  };
}

export const flag = (value: string) => choice("true", "false")(value) === "true";
export const count = integer(0, 1_000_000_000);
export const timestamp = integer(1, 253_402_300_799);
export const digest = (value: string) => {
  if (!/^sha256:[a-f0-9]{64}$/.test(value)) throw new Error("invalid digest");
  return value;
};
export const optionalDigest = (value: string) => value === "none" ? value : digest(value);
export const occurrenceId = (value: string) => {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,95}$/.test(value)) throw new Error("invalid occurrence id");
  return value;
};

// asOf is the publisher's captured evaluation time. The consumer must
// independently verify all evidence against its own current clock.
export const envelope = {
  schemaVersion: choice("1"),
  subjectDigest: digest,
  sequence: integer(1, Number.MAX_SAFE_INTEGER),
  observedAt: timestamp,
  asOf: timestamp,
  expiresAt: timestamp,
};
type Evidence = Parsed<typeof envelope> & { source: string; occurrenceId?: string };

export function fresh(evidence: Evidence, now = evidence.asOf): boolean {
  const { observedAt, asOf, expiresAt } = evidence;
  return Number.isSafeInteger(now) && observedAt <= asOf && asOf <= now &&
    now < expiresAt && expiresAt - observedAt <= 300;
}

export function proposal(evidence: Evidence, scenario: string, decision: string, reason: string): Data {
  const { schemaVersion, source, subjectDigest, sequence, observedAt, asOf, expiresAt, occurrenceId } = evidence;
  return {
    schemaVersion,
    source,
    subjectDigest,
    sequence: String(sequence),
    observedAt: String(observedAt),
    asOf: String(asOf),
    expiresAt: String(expiresAt),
    ...(occurrenceId === undefined ? {} : { occurrenceId }),
    policyVersion: "1",
    scenario,
    decision,
    reason,
  };
}

export function write(id: HandlerOutputId, result: Data) {
  for (const [key, value] of Object.entries(result)) apsides.writeOutput(id, key, value);
}
