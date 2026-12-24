// The expected answers: the original's own code, with the intended fixes of
// intended.ts applied to it unless asked otherwise, called through the protocol.
// Nothing here works a result out for itself.

import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import {
  decode,
  encode,
  encodeError,
  Unencodable,
  type Outcome,
  type Wire,
} from "./codec.ts";
import { ALL_FIXES, withFixes } from "./intended.ts";
import { FORBIDDEN_FIELD, LIVE_METHODS, MODULES } from "./ops.ts";

type AnyFunction = (...args: unknown[]) => unknown;
type Exports = Record<string, unknown>;

/** The slice of the original's DishClient the validator uses. */
export interface ReferenceDishClient {
  encodeRequest(json: object): Uint8Array;
  decodeResponse(bytes: Uint8Array): Record<string, unknown>;
  [method: string]: unknown;
}

export interface Oracle {
  modules: Record<string, Exports>;
  protoset: Uint8Array;
  codec: ReferenceDishClient;
  /** null when the op is not one this side can answer. */
  answer(op: string, args: Wire[]): Promise<Outcome | null>;
  /** The original's own result, for building inputs out of earlier outputs. */
  call(op: string, ...args: unknown[]): unknown;
}

/** Refuses to talk to anything but this machine, whatever a case says. */
export function assertLoopback(url: string): void {
  const { hostname, protocol } = new URL(url);
  if (hostname !== "127.0.0.1" || protocol !== "http:")
    throw new Error(`refusing to contact ${url}: the validator only talks to 127.0.0.1`);
}

function guardFetch(): void {
  const real = globalThis.fetch;
  const marked = real as typeof fetch & { loopbackOnly?: boolean };
  if (marked.loopbackOnly) return;
  const guarded = ((input: string | URL | globalThis.Request, init?: RequestInit) => {
    assertLoopback(input instanceof globalThis.Request ? input.url : String(input));
    return real(input, init);
  }) as typeof fetch & { loopbackOnly?: boolean };
  guarded.loopbackOnly = true;
  globalThis.fetch = guarded;
}

/** Class methods whose argument at this position is a Set in the original. */
const SET_ARGUMENTS: Record<string, number> = { "clientTotals.ClientTotalsCore.observe": 6 };

export async function loadOracle(reference: string, fixes: string[] = ALL_FIXES): Promise<Oracle> {
  if (!existsSync(join(reference, "core", "telemetry.ts")))
    throw new Error(
      `no original app at ${reference}. Run "npm run reference", or set DISHYLINK_REFERENCE.`,
    );
  guardFetch();
  const modules: Record<string, Exports> = {};
  for (const [name, file] of Object.entries(MODULES))
    modules[name] = (await import(
      withFixes(pathToFileURL(join(reference, "core", file)).href, fixes)
    )) as Exports;

  const protoset = new Uint8Array(readFileSync(join(reference, "public", "dish.protoset")));
  const DishClient = modules.dishClient.DishClient as {
    load(target: string, options: object): Promise<ReferenceDishClient>;
  };
  const clientFor = (target: string, handleUrl: string) => {
    assertLoopback(handleUrl);
    return DishClient.load(target, { handleUrl, protosetBytes: protoset });
  };
  const codec = await clientFor("dish", "http://127.0.0.1:9/unused");

  const grpcWebUnaryCall = modules.grpcWeb.grpcWebUnaryCall as (
    url: string,
    request: Uint8Array,
    signal: undefined,
    options: { fetch: typeof fetch },
  ) => Promise<Uint8Array>;

  const special: Record<string, (args: unknown[]) => unknown> = {
    "grpcWeb.decodeReply": ([reply]) => {
      const { status, headers, body } = reply as {
        status: number;
        headers: Record<string, string>;
        body: Uint8Array;
      };
      return grpcWebUnaryCall("http://127.0.0.1:9/unused", new Uint8Array(), undefined, {
        fetch: async () => new Response(body as unknown as BodyInit, { status, headers }),
      });
    },
    "device.encodeRequest": ([json]) => codec.encodeRequest(json as object),
    "device.decodeResponse": ([body]) => codec.decodeResponse(body as Uint8Array),
    "dataMeter.cycleFromParams": ([query, nowMs]) =>
      (modules.dataMeter.cycleFromParams as AnyFunction)(
        new URLSearchParams(query as string),
        nowMs,
      ),
    // The original has no such method: refusing is the protocol's own rule.
    "live.rawField": ([, , field]) => {
      if (field === FORBIDDEN_FIELD) throw new Error("get_ping is never sent");
      throw new Error("only the refusal of get_ping is defined");
    },
  };
  // Reading the schema is most of the cost of a client, and a client keeps no state.
  const clients = new Map<string, Promise<ReferenceDishClient>>();
  for (const method of LIVE_METHODS)
    special[`live.${method}`] = async ([target, url, ...rest]) => {
      const key = `${target as string} ${url as string}`;
      const held = clients.get(key) ?? clientFor(target as string, url as string);
      clients.set(key, held);
      const client = await held;
      return (client[method] as AnyFunction).apply(client, rest);
    };

  function runSequence(op: string, Class: new (...args: unknown[]) => object, args: unknown[]) {
    const { new: construct, calls } = args[0] as { new: unknown[]; calls: [string, unknown[]][] };
    const instance = new Class(...construct) as Record<string, AnyFunction>;
    // Each result is written down as it is returned: these classes hand out
    // their live state, which later calls go on to change.
    return calls.map(([method, callArgs]): Wire => {
      const setAt = SET_ARGUMENTS[`${op}.${method}`];
      const passed = callArgs.map((arg, index) =>
        index === setAt ? new Set(arg as unknown[]) : arg,
      );
      return encode(instance[method](...passed));
    });
  }

  const find = (op: string): unknown => {
    const dot = op.indexOf(".");
    const exports = modules[op.slice(0, dot)];
    const name = op.slice(dot + 1);
    return exports && Object.hasOwn(exports, name) ? exports[name] : undefined;
  };

  return {
    modules,
    protoset,
    codec,
    call(op, ...args) {
      return (find(op) as AnyFunction)(...args);
    },
    async answer(op, wireArgs) {
      const args = wireArgs.map(decode);
      try {
        if (special[op]) return { ok: encode(await special[op](args)) };
        const exported = find(op);
        if (typeof exported !== "function") return null;
        if (/^class\b/.test(Function.prototype.toString.call(exported)))
          return {
            ok: runSequence(op, exported as new (...a: unknown[]) => object, args),
          };
        return { ok: encode((exported as AnyFunction)(...args)) };
      } catch (error) {
        if (error instanceof Unencodable) throw error;
        return { err: encodeError(error) };
      }
    },
  };
}
