// Collects inputs from the original's own test files.
//
// Those tests record how real hardware behaved, so their inputs are worth
// keeping; what they assert is not used at all. Each file is run against stand-ins
// that note every call a test makes into core/, and the calls are written to
// corpus/mined.json as cases. Run it again when the reference commit moves.

import { existsSync, readFileSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { basename, dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { encode, Unencodable, type Wire } from "./codec.ts";
import { LOCAL_TIME_OPS, MODULES, UNCOVERED } from "./ops.ts";
import { referencePath, VALIDATOR_DIR } from "./paths.ts";

interface Mined {
  op: string;
  args: Wire[];
  from: string;
}

const reference = referencePath();
const cases = new Map<string, Mined>();
const skipped = new Map<string, number>();
let file = "";

const keep = (op: string, args: Wire[]): void => {
  const key = JSON.stringify([op, args]);
  if (!cases.has(key)) cases.set(key, { op, args, from: file });
};
const skip = (op: string): void => {
  skipped.set(op, (skipped.get(op) ?? 0) + 1);
};

// ── Stand-ins for the core modules ─────────────────────────────────────────

const CLOCK_READERS = new Set([
  "routerPresence.freshDownstreamRouterIds",
  "routerPresence.routerPresence",
]);

/** What a stored rule holds. Tests also carry fields of an older stored form,
 *  which the original's store takes off before core sees a rule. */
const RULE_FIELDS = new Set(
  [.../export interface MeterRule \{([\s\S]*?)\n\}/.exec(readFileSync(join(reference, "core", "dataMeter.ts"), "utf8"))![1].matchAll(/^ {2}(\w+)\??:/gm)].map(([, name]) => name),
);
const asStored = (rule: object): object => Object.fromEntries(Object.entries(rule).filter(([name]) => RULE_FIELDS.has(name)));

/** Whether a call means the same once its arguments have been copied. */
const crosses = (op: string, args: unknown[]): boolean =>
  // It compares items by identity, which a copy does not keep.
  op !== "dataMeter.listChanged" || !args.flat().some((item) => typeof item === "object" && item !== null);

type AnyFunction = (...args: unknown[]) => unknown;
const wrapped: Record<string, Record<string, unknown>> = {};
(globalThis as Record<string, unknown>).__mined = wrapped;

function recordFunction(op: string, real: AnyFunction): AnyFunction {
  return (...args) => {
    // Written down before the call, in case it changes what it is given.
    try {
      if (!crosses(op, args)) {
        skip(op);
        return real(...args);
      }
      const given = [...args];
      if (op === "deviceGroup.projectGroupRules") {
        const options = args[0] as { rules: object[] };
        given[0] = { ...options, rules: options.rules.map(asStored) };
      }
      const passed = given.map(encode);
      if (op === "dataMeter.cycleFromParams") passed[0] = String(args[0]);
      // Without its `nowMs` this one reads the clock, so no two answers agree.
      const readsClock = CLOCK_READERS.has(op) && args.length < 2;
      if (!(op in UNCOVERED) && !readsClock) keep(op, passed);
    } catch (error) {
      if (!(error instanceof Unencodable)) throw error;
      skip(op);
    }
    return real(...args);
  };
}

const sequences: { op: string; new: Wire[]; calls: Wire[]; from: string; bad: boolean }[] = [];

function recordClass(op: string, Real: new (...args: unknown[]) => object) {
  return new Proxy(Real, {
    construct(target, args, newTarget: AnyFunction) {
      const record = { op, new: [] as Wire[], calls: [] as Wire[], from: file, bad: false };
      try {
        record.new = args.map((arg) =>
          encode(typeof (arg as Iterable<unknown>)?.[Symbol.iterator] === "function" && typeof arg !== "string" ? [...(arg as Iterable<unknown>)] : arg),
        );
      } catch {
        record.bad = true;
      }
      sequences.push(record);
      const instance = Reflect.construct(target, args, newTarget) as Record<string, unknown>;
      return new Proxy(instance, {
        get(held, name, receiver) {
          const value = Reflect.get(held, name, held) as unknown;
          // A host's subclass adds methods of its own, which call back into these.
          if (typeof value === "function" && !Object.hasOwn(Real.prototype as object, name))
            return value.bind(receiver);
          if (typeof value !== "function" || typeof name !== "string") return value;
          return (...callArgs: unknown[]) => {
            try {
              record.calls.push([name, callArgs.map(encode)]);
            } catch {
              record.bad = true;
            }
            return (value as AnyFunction).apply(held, callArgs);
          };
        },
      });
    },
  });
}

const RECORDED_CLASSES = new Set([
  "TelemetryAccumulator",
  "ThroughputTracker",
  "ClientTotalsCore",
  "AlertEngine",
  "NotificationThrottle",
]);

for (const [name, path] of Object.entries(MODULES)) {
  const real = (await import(pathToFileURL(join(reference, "core", path)).href)) as Record<
    string,
    unknown
  >;
  wrapped[name] = {};
  for (const [key, value] of Object.entries(real)) {
    if (RECORDED_CLASSES.has(key))
      wrapped[name][key] = recordClass(`${name}.${key}`, value as new () => object);
    else if (typeof value === "function" && !/^class\b/.test(String(value)))
      wrapped[name][key] = recordFunction(`${name}.${key}`, value as AnyFunction);
    else wrapped[name][key] = value;
  }
}

// ── A stand-in for vitest: runs the tests, asserts nothing ─────────────────

const pending: (() => unknown)[] = [];
const before: (() => unknown)[] = [];
const after: (() => unknown)[] = [];
const quiet = (): unknown =>
  new Proxy(() => undefined, {
    get: (_target, name) => (name === "then" ? undefined : quiet()),
    apply: () => quiet(),
  });
const expect = Object.assign(
  (value: unknown) => {
    if (value instanceof Promise) value.catch(() => undefined);
    if (typeof value === "function" && value.length === 0)
      try {
        const outcome = (value as AnyFunction)();
        if (outcome instanceof Promise) outcome.catch(() => undefined);
      } catch {
        // The test expects a throw; the call was recorded before it happened.
      }
    return quiet();
  },
  { any: quiet, objectContaining: quiet, arrayContaining: quiet, closeTo: quiet, stringContaining: quiet },
);
const addTest = (_name: string, run: () => unknown): void => void pending.push(run);
const test = Object.assign(addTest, {
  skip: () => undefined,
  each:
    (rows: readonly unknown[]) =>
    (_name: string, run: AnyFunction): void => {
      for (const row of rows) pending.push(() => (Array.isArray(row) ? run(...row) : run(row)));
    },
});
const describe = Object.assign((_name: string, body: () => void) => body(), {
  each:
    (rows: readonly unknown[]) =>
    (_name: string, body: AnyFunction): void => {
      for (const row of rows) void (Array.isArray(row) ? body(...row) : body(row));
    },
});
const fakeFn = (implementation?: AnyFunction) => {
  let current = implementation;
  const fn = Object.assign((...args: unknown[]) => current?.(...args), {
    mock: { calls: [] },
    mockImplementation: (next: AnyFunction) => ((current = next), fn),
    mockResolvedValue: (value: unknown) => ((current = async () => value), fn),
    mockReturnValue: (value: unknown) => ((current = () => value), fn),
  });
  return fn;
};
(globalThis as Record<string, unknown>).__vitest = {
  describe,
  test,
  it: test,
  expect,
  beforeEach: (run: () => unknown) => void before.push(run),
  afterEach: (run: () => unknown) => void after.push(run),
  beforeAll: (run: () => unknown) => void pending.push(run),
  afterAll: () => undefined,
  vi: {
    fn: fakeFn,
    spyOn: fakeFn,
    mock: () => undefined,
    mocked: (value: unknown) => value,
    // Time is left real: only what a test calls matters, not when.
    useFakeTimers: () => undefined,
    useRealTimers: () => undefined,
    setSystemTime: () => undefined,
    advanceTimersByTimeAsync: async () => undefined,
    stubGlobal: () => undefined,
    unstubAllGlobals: () => undefined,
  },
};

const moduleOf = (path: string): string | undefined =>
  Object.keys(MODULES).find((name) => join(reference, "core", MODULES[name]) === path);

registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "vitest") return { url: "mined:vitest", shortCircuit: true };
    const parent = context.parentURL?.startsWith("file:") ? fileURLToPath(context.parentURL.split("?")[0]) : "";
    // The collector's tests drive core through its store, so that is a caller too.
    if (/\.test\.m?ts$/.test(parent) || parent.startsWith(join(reference, "collector"))) {
      const target = specifier.startsWith("@core/")
        ? join(reference, "core", specifier.slice(6))
        : specifier.startsWith(".")
          ? join(dirname(parent), specifier)
          : null;
      const path = target?.replace(/(\.ts)?$/, ".ts");
      const name = path && moduleOf(path);
      if (name) return { url: `mined:core/${name}`, shortCircuit: true };
      if (path && existsSync(path)) return next(pathToFileURL(path).href, context);
    }
    return next(specifier, context);
  },
  load(url, context, next) {
    if (!url.startsWith("mined:")) return next(url, context);
    const name = url.slice("mined:core/".length);
    const held = url === "mined:vitest" ? "__vitest" : `__mined[${JSON.stringify(name)}]`;
    const exports = (url === "mined:vitest"
      ? (globalThis as Record<string, unknown>).__vitest
      : wrapped[name]) as object;
    const source = [
      `const held = globalThis.${held};`,
      ...Object.keys(exports).map((key) => `export const ${key} = held[${JSON.stringify(key)}];`),
    ].join("\n");
    return { format: "module", source, shortCircuit: true };
  },
});

// ── The run ────────────────────────────────────────────────────────────────

// No test may reach a network from here, whatever it tries.
globalThis.fetch = () => Promise.reject(new Error("the miner has no network"));

// Some tests read the schema by a path relative to the app's root.
process.chdir(reference);

const files = [
  ...readdirSync(join(reference, "core"))
    .filter((name) => name.endsWith(".test.ts"))
    // Opens real sockets, and has nothing the protocol can carry.
    .filter((name) => name !== "routerDial.test.ts")
    .map((name) => join("core", name)),
  ...readdirSync(join(reference, "src", "lib"))
    .filter((name) => /^(telemetry\..*|energySummary|outageEvents|throughputTracker)\.test\.ts$/.test(name))
    .map((name) => join("src", "lib", name)),
  "collector/clientTotals.test.mts",
];

for (const name of files) {
  file = name;
  pending.length = 0;
  before.length = 0;
  after.length = 0;
  let ran = 0;
  let threw = 0;
  try {
    await import(pathToFileURL(join(reference, name)).href);
  } catch (error) {
    console.log(`  ${name}: did not load (${(error as Error).message.split("\n")[0]})`);
    continue;
  }
  const already = cases.size;
  for (const run of pending) {
    ran += 1;
    try {
      for (const prepare of before) await prepare();
      await Promise.race([
        run(),
        new Promise((_, reject) => setTimeout(() => reject(new Error("slow")), 300).unref()),
      ]);
    } catch (error) {
      // With assertions silenced a test may trip over a missing value; what it
      // called before that is still recorded.
      threw += 1;
      if (process.env.MINE_DEBUG) console.log(error);
    }
    // They delete the temporary files their tests wrote.
    for (const tidy of after) await tidy();
  }
  console.log(`  ${name}: ${ran} tests (${threw} stopped early), ${cases.size - already} calls`);
}

for (const record of sequences) {
  file = record.from;
  if (record.bad) skip(record.op);
  else if (record.calls.length > 0) keep(record.op, [{ new: record.new, calls: record.calls }]);
}

// A few tests replay hours of polling in a loop. The generated cases do that too,
// so the committed file keeps a spread of each op's calls and leaves out the vast ones.
const MOST_PER_OP = 100;
const LARGEST_CASE = 60_000;
const byOp = Map.groupBy(cases.values(), (item) => item.op);
const kept: Mined[] = [];
for (const [op, items] of byOp) {
  const small = items.filter((item) => JSON.stringify(item).length <= LARGEST_CASE);
  const stride = Math.max(1, small.length / MOST_PER_OP);
  const spread = small.filter((_, index) => Math.floor(index / stride) !== Math.floor((index - 1) / stride));
  if (spread.length < items.length) console.log(`  ${op}: kept ${spread.length} of ${items.length}`);
  kept.push(...spread);
}

const out = join(VALIDATOR_DIR, "corpus", "mined.json");
mkdirSync(dirname(out), { recursive: true });
const all = kept.sort((a, b) => (a.op < b.op ? -1 : a.op > b.op ? 1 : 0));
writeFileSync(out, `[\n${all.map((item) => JSON.stringify(item)).join(",\n")}\n]\n`);
const local = all.filter((item) => LOCAL_TIME_OPS.has(item.op)).length;
console.log(`${all.length} cases (${local} local-time) in ${basename(out)}`);
for (const [op, count] of skipped) console.log(`  not expressible: ${op} × ${count}`);
process.exit(0);
