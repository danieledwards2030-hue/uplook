// Values as PROTOCOL.md writes them, in both directions.

export type Wire = null | boolean | number | string | Wire[] | { [key: string]: Wire };

export interface Request {
  id: number;
  op: string;
  args: Wire[];
}

export interface WireError {
  kind: string;
  message?: string;
  grpcStatus?: Wire;
  /** Only the oracle adds this: the original's catalog key for the error. */
  key?: string;
}

export type Outcome = { ok: Wire } | { err: WireError };

export class Unencodable extends Error {}

export const UNDEFINED: Wire = { $: "undefined" };
export const date = (ms: number): Wire => ({ $: "date", ms });
export const bytes = (value: Uint8Array): Wire => ({
  $: "bytes",
  v: Buffer.from(value).toString("base64"),
});
export const map = (entries: [Wire, Wire][]): Wire => ({ $: "map", v: entries });

export function encode(value: unknown): Wire {
  if (value === undefined) return UNDEFINED;
  if (value === null || typeof value === "boolean" || typeof value === "string") return value;
  if (typeof value === "number")
    return Number.isFinite(value) ? value : { $: "num", v: String(value) };
  if (typeof value !== "object") throw new Unencodable(`cannot encode a ${typeof value}`);
  if (Array.isArray(value)) return Array.from(value, encode);
  if (value instanceof Date) return date(value.getTime());
  if (value instanceof Uint8Array) return bytes(value);
  if (value instanceof Map) return map([...value].map(([k, v]) => [encode(k), encode(v)]));
  // The protocol has no Set; an array in insertion order is the closest it can say.
  if (value instanceof Set) return [...value].map(encode);
  if (value instanceof URLSearchParams) return value.toString();
  const proto = Object.getPrototypeOf(value) as unknown;
  if (proto !== Object.prototype && proto !== null)
    throw new Unencodable(`cannot encode a ${(value as object).constructor.name}`);
  const out: { [key: string]: Wire } = {};
  for (const [key, item] of Object.entries(value))
    if (item !== undefined) out[key] = encode(item);
  return out;
}

export function decode(wire: Wire): unknown {
  if (wire === null || typeof wire !== "object") return wire;
  if (Array.isArray(wire)) return wire.map(decode);
  switch (wire.$) {
    case undefined:
      return Object.fromEntries(Object.entries(wire).map(([k, v]) => [k, decode(v)]));
    case "undefined":
      return undefined;
    case "num":
      return Number(wire.v);
    case "bytes":
      return new Uint8Array(Buffer.from(wire.v as string, "base64"));
    case "date":
      return new Date(wire.ms as number);
    case "map":
      return new Map((wire.v as [Wire, Wire][]).map(([k, v]) => [decode(k), decode(v)]));
    default:
      throw new Error(`unknown value tag ${JSON.stringify(wire.$)}`);
  }
}

export function encodeError(error: unknown): WireError {
  const out: WireError = {
    kind: "error",
    message: error instanceof Error ? error.message : String(error),
  };
  const held = error as { grpcStatus?: unknown; key?: unknown; name?: unknown } | null;
  if (typeof held?.grpcStatus === "number") out.grpcStatus = encode(held.grpcStatus);
  if (held?.name === "LocalizedError" && typeof held.key === "string") out.key = held.key;
  return out;
}
