// Deciding whether two protocol values are the same, and saying where they are not.

import type { Outcome, Wire } from "./codec.ts";

export interface Difference {
  path: string;
  original: string;
  rust: string;
}

const MAX_DIFFERENCES = 5;
const RELATIVE_TOLERANCE = 1e-9;

export function sameNumber(a: number, b: number): boolean {
  if (a === b) return true;
  // PROTOCOL.md allows a relative 1e-9, which on an epoch in milliseconds is
  // nearly two seconds. That slack is for rounding, so it is not extended to
  // whole numbers: a timestamp, counter or index is right or wrong.
  if (Number.isSafeInteger(a) && Number.isSafeInteger(b)) return false;
  return Math.abs(a - b) <= RELATIVE_TOLERANCE * Math.max(Math.abs(a), Math.abs(b));
}

export function show(value: Wire | undefined): string {
  if (value === undefined) return "(absent)";
  const text = JSON.stringify(value);
  return text.length > 200 ? `${text.slice(0, 200)}… (${text.length} chars)` : text;
}

const tagOf = (value: Wire): string => {
  if (value === null) return "null";
  if (Array.isArray(value)) return "array";
  if (typeof value !== "object") return typeof value;
  return typeof value.$ === "string" ? `$${value.$}` : "object";
};

const step = (path: string, key: string): string =>
  /^[A-Za-z_]\w*$/.test(key) ? `${path}.${key}` : `${path}[${JSON.stringify(key)}]`;

export function compareValues(original: Wire, rust: Wire, path = "result"): Difference[] {
  const found: Difference[] = [];
  const walk = (a: Wire | undefined, b: Wire | undefined, at: string): void => {
    if (found.length >= MAX_DIFFERENCES) return;
    const differ = (): void => {
      found.push({ path: at, original: show(a), rust: show(b) });
    };
    if (a === undefined || b === undefined) {
      if (a !== b) differ();
      return;
    }
    if (typeof a === "number" && typeof b === "number") {
      if (!sameNumber(a, b)) differ();
      return;
    }
    const tag = tagOf(a);
    if (tag !== tagOf(b)) return differ();
    if (tag === "array") {
      const [left, right] = [a as Wire[], b as Wire[]];
      if (left.length !== right.length)
        found.push({ path: `${at}.length`, original: `${left.length}`, rust: `${right.length}` });
      for (let i = 0; i < Math.min(left.length, right.length); i++)
        walk(left[i], right[i], `${at}[${i}]`);
      return;
    }
    if (tag === "object" || tag.startsWith("$")) {
      const [left, right] = [a as Record<string, Wire>, b as Record<string, Wire>];
      for (const key of new Set([...Object.keys(left), ...Object.keys(right)]))
        walk(
          Object.hasOwn(left, key) ? left[key] : undefined,
          Object.hasOwn(right, key) ? right[key] : undefined,
          step(at, key),
        );
      return;
    }
    if (a !== b) differ();
  };
  walk(original, rust, path);
  return found;
}

export function compareOutcomes(original: Outcome, rust: Outcome): Difference[] {
  if ("err" in original && "err" in rust) {
    const [a, b] = [original.err.grpcStatus, rust.err.grpcStatus];
    if (a === undefined && b === undefined) return [];
    if (a === undefined || b === undefined)
      return [{ path: "err.grpcStatus", original: show(a), rust: show(b) }];
    return compareValues(a, b, "err.grpcStatus");
  }
  if ("err" in original)
    return [
      {
        path: "result",
        original: `fails: ${original.err.message ?? ""}`,
        rust: show((rust as { ok: Wire }).ok),
      },
    ];
  if ("err" in rust)
    return [
      { path: "result", original: show(original.ok), rust: `fails: ${rust.err.message ?? ""}` },
    ];
  return compareValues(original.ok, rust.ok);
}
