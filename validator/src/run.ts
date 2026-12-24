// Splitting a run into parts, running them two at a time, and adding them up.

import { fork, type ChildProcess } from "node:child_process";
import { join } from "node:path";
import { GENERAL_ZONE, LOCAL_TIME_OPS, MODULES, TIME_ZONES, UNCOVERED } from "./ops.ts";
import { INTENDED } from "./intended.ts";
import { VALIDATOR_DIR } from "./paths.ts";
import { matchesOnly, type Failure, type IntendedCount, type OpCount, type PartResult, type PartSpec } from "./worker.ts";

export interface RunOptions {
  reference: string;
  probe: string[];
  seed: string;
  scale: number;
  only: string[];
  zones?: string[];
  audit?: boolean;
  onPart?: (result: PartResult) => void;
}

export interface RunResult {
  ops: Record<string, OpCount>;
  intended: Record<string, IntendedCount>;
  failures: Failure[];
  violations: string[];
  otherWords: number;
  restarts: number;
  parts: PartResult[];
}

/** Each worker waits while its probe answers, so this is also the number of
 *  processes doing any work. */
const AT_ONCE = 2;
const running = new Set<ChildProcess>();

export const tsxArguments = ["--import", import.meta.resolve("tsx")];

function runPart(spec: PartSpec): Promise<PartResult> {
  return new Promise((resolve, reject) => {
    const child = fork(join(VALIDATOR_DIR, "src", "worker.ts"), {
      env: { ...process.env, TZ: spec.zone },
      execArgv: tsxArguments,
      cwd: VALIDATOR_DIR,
    });
    running.add(child);
    let result: PartResult | null = null;
    child.on("message", (message) => (result = message as PartResult));
    child.on("exit", (code) => {
      running.delete(child);
      if (result) resolve(result);
      else reject(new Error(`the ${spec.kind} part (${spec.zone}) stopped with ${code}`));
    });
    child.send(spec);
  });
}

export async function run(options: RunOptions): Promise<RunResult> {
  const { reference, probe, seed, scale, only } = options;
  const wants = matchesOnly(only);
  const base = { reference, probe, seed, scale, only, audit: options.audit };
  const parts: PartSpec[] = [];
  // A filter naming a module or op decides which parts have anything to do.
  const mayWant = (prefix: string) => only.length === 0 || only.some((pattern) => pattern.startsWith(prefix) || prefix.startsWith(pattern));
  if (mayWant("live.")) parts.push({ ...base, kind: "live", zone: GENERAL_ZONE });
  if (only.length === 0 || only.some((pattern) => !pattern.startsWith("live."))) parts.push({ ...base, kind: "pure", zone: GENERAL_ZONE });
  if ([...LOCAL_TIME_OPS].some(wants))
    for (const zone of options.zones ?? TIME_ZONES) parts.push({ ...base, kind: "local-time", zone });

  const results: PartResult[] = [];
  const queue = [...parts];
  const lane = async () => {
    for (let spec = queue.shift(); spec; spec = queue.shift()) {
      const result = await runPart(spec);
      results.push(result);
      options.onPart?.(result);
    }
  };
  try {
    await Promise.all(Array.from({ length: AT_ONCE }, lane));
  } finally {
    for (const child of running) child.kill();
  }

  const ops: Record<string, OpCount> = {};
  for (const part of results)
    for (const [op, count] of Object.entries(part.ops)) {
      const total = (ops[op] ??= { pass: 0, fail: 0, notPorted: 0, refused: 0, sources: {} });
      total.pass += count.pass;
      total.fail += count.fail;
      total.notPorted += count.notPorted;
      total.refused += count.refused;
      for (const [source, cases] of Object.entries(count.sources)) total.sources[source] = (total.sources[source] ?? 0) + cases;
    }
  const intended = Object.fromEntries(
    INTENDED.map(({ id }) => {
      const counts = results.flatMap((part) => part.intended[id] ?? []);
      const sum = (pick: "followed" | "unfixed" | "wrong" | "notPorted") => counts.reduce((total, count) => total + count[pick], 0);
      return [id, { followed: sum("followed"), unfixed: sum("unfixed"), wrong: sum("wrong"), notPorted: sum("notPorted"), ops: [...new Set(counts.flatMap((count) => count.ops))].sort() }];
    }),
  );
  return {
    ops,
    intended,
    failures: results.flatMap((part) => part.failures),
    violations: results.flatMap((part) => part.violations),
    otherWords: results.reduce((sum, part) => sum + part.otherWords, 0),
    restarts: results.reduce((sum, part) => sum + part.restarts, 0),
    parts: results,
  };
}

/** Exports of the original that have neither a case nor a stated reason. */
export async function unaccountedExports(reference: string, covered: Set<string>): Promise<string[]> {
  const { loadOracle } = await import("./oracle.ts");
  const { modules } = await loadOracle(reference);
  return Object.keys(MODULES).flatMap((name) =>
    Object.entries(modules[name])
      .filter(([, value]) => typeof value === "function")
      .map(([key]) => `${name}.${key}`)
      .filter((op) => !covered.has(op) && !(op in UNCOVERED)),
  );
}
