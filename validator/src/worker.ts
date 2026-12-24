// One part of a run, in a process of its own so that TZ can be its own.

import { createServer } from "node:net";
import type { AddressInfo } from "node:net";
import { buildCases, loadFixtures } from "./cases/index.ts";
import { fakeReplies, liveCases } from "./cases/protocol.ts";
import type { Outcome, Wire } from "./codec.ts";
import { compareOutcomes, compareValues, type Difference } from "./compare.ts";
import { FakeDevice, FIXED_SCENARIOS, type SeenRequest } from "./fakeDevice.ts";
import { ALL_FIXES, intendedFor } from "./intended.ts";
import { loadOracle, type Oracle } from "./oracle.ts";
import { ProbeClient, type Answer } from "./probeClient.ts";
import { Schema } from "./schema.ts";

export interface PartSpec {
  kind: "pure" | "local-time" | "live";
  zone: string;
  reference: string;
  probe: string[];
  seed: string;
  scale: number;
  only: string[];
  /** Also ask the original about ops no fix should reach. */
  audit?: boolean;
}

export interface Failure {
  op: string;
  zone: string;
  source: string;
  scenario?: string;
  /** The intended differences this case turns on, if any. */
  intended?: string[];
  /** The answer is the original's own, bug included. */
  unfixed?: boolean;
  differences: Difference[];
  request: { op: string; args: Wire[] };
}

/** Cases where an intended fix changes the answer. */
export interface IntendedCount {
  followed: number;
  /** Answered as the original does, so the fix is missing. */
  unfixed: number;
  /** Neither the one nor the other. */
  wrong: number;
  notPorted: number;
  ops: string[];
}

export interface OpCount {
  pass: number;
  fail: number;
  notPorted: number;
  /** How many of the cases the original itself refuses. */
  refused: number;
  sources: Record<string, number>;
}

export interface PartResult {
  spec: PartSpec;
  ops: Record<string, OpCount>;
  intended: Record<string, IntendedCount>;
  failures: Failure[];
  /** Same failure on both sides, but the original names a different message. */
  otherWords: number;
  violations: string[];
  restarts: number;
  elapsedMs: number;
}

const FAILURES_KEPT_PER_OP = 10;
const BATCH = 32;

export const matchesOnly = (only: string[]) => (op: string) =>
  only.length === 0 || only.some((pattern) => (pattern.endsWith("$") ? op === pattern.slice(0, -1) : op.startsWith(pattern)));

class Tally {
  readonly result: PartResult;
  constructor(spec: PartSpec) {
    this.result = { spec, ops: {}, intended: {}, failures: [], otherWords: 0, violations: [], restarts: 0, elapsedMs: 0 };
  }

  record(op: string, args: Wire[], source: string, original: Outcome, answer: Answer, extra: { scenario?: string; differences?: Difference[]; change?: Change | null } = {}): void {
    const { ops, failures, spec } = this.result;
    const count = (ops[op] ??= { pass: 0, fail: 0, notPorted: 0, refused: 0, sources: {} });
    count.sources[source] = (count.sources[source] ?? 0) + 1;
    if ("err" in original) count.refused += 1;
    const sent = extra.differences ?? [];
    // Saying "unsupported" is no excuse for having sent something it should not have.
    if ("unsupported" in answer && sent.length === 0) {
      this.noteIntended(op, extra.change, "notPorted");
      return void (count.notPorted += 1);
    }
    const differences =
      "unsupported" in answer
        ? sent
        : "broken" in answer
          ? [{ path: "probe", original: "an answer", rust: answer.broken }]
          : [...this.judge(op, original, answer), ...sent];
    if (differences.length === 0) {
      count.pass += 1;
      this.noteIntended(op, extra.change, "followed");
      return;
    }
    count.fail += 1;
    const unfixed = Boolean(extra.change && sent.length === 0 && ("ok" in answer || "err" in answer) && compareOutcomes(extra.change.original, answer as Outcome).length === 0);
    this.noteIntended(op, extra.change, unfixed ? "unfixed" : "wrong");
    if (failures.filter((failure) => failure.op === op).length < FAILURES_KEPT_PER_OP)
      failures.push({ op, zone: spec.zone, source, scenario: extra.scenario, ...(extra.change ? { intended: extra.change.ids, unfixed } : {}), differences, request: { op, args } });
  }

  private noteIntended(op: string, change: Change | null | undefined, how: "followed" | "unfixed" | "wrong" | "notPorted"): void {
    for (const id of change?.ids ?? []) {
      const count = (this.result.intended[id] ??= { followed: 0, unfixed: 0, wrong: 0, notPorted: 0, ops: [] });
      count[how] += 1;
      if (!count.ops.includes(op)) count.ops.push(op);
    }
  }

  private judge(op: string, original: Outcome, answer: Outcome): Difference[] {
    if ("err" in original && "err" in answer && original.err.key && !(answer.err.message ?? "").includes(original.err.key))
      this.result.otherWords += 1;
    if (op === "device.encodeRequest" && "ok" in original && "ok" in answer) return requestDifferences(original.ok, answer.ok);
    return compareOutcomes(original, answer);
  }
}

/** What an intended fix makes of a case: the original's answer without it, and
 *  the fixes the expected answer would not come out right without. */
interface Change {
  original: Outcome;
  ids: string[];
}

const variants = new Map<string, Promise<Oracle>>();
const variant = (reference: string, fixes: string[]): Promise<Oracle> => {
  const key = fixes.join();
  const held = variants.get(key) ?? loadOracle(reference, fixes);
  variants.set(key, held);
  return held;
};

async function changeOf(reference: string, op: string, args: Wire[], expected: Outcome): Promise<Change | null> {
  const possible = intendedFor(op);
  if (possible.length === 0) return null;
  const original = (await (await variant(reference, [])).answer(op, args))!;
  if (compareOutcomes(expected, original).length === 0) return null;
  if (possible.length === 1) return { original, ids: possible };
  const ids: string[] = [];
  for (const id of possible) {
    const without = await variant(reference, ALL_FIXES.filter((other) => other !== id));
    if (compareOutcomes(expected, (await without.answer(op, args))!).length > 0) ids.push(id);
  }
  return { original, ids };
}

let schema: Schema;

function requestDifferences(original: Wire, rust: Wire): Difference[] {
  const read = (value: Wire): Uint8Array | null => {
    const held = value as { $?: Wire; v?: Wire } | null;
    return held?.$ === "bytes" && typeof held.v === "string" ? new Uint8Array(Buffer.from(held.v, "base64")) : null;
  };
  const [a, b] = [read(original), read(rust)];
  if (!a || !b) return compareValues(original, rust);
  try {
    return compareValues(schema.describeRequest(a), schema.describeRequest(b), "request");
  } catch (error) {
    return [{ path: "request", original: "decodes", rust: `does not: ${(error as Error).message}` }];
  }
}

async function runPure(spec: PartSpec, oracle: Oracle, probe: ProbeClient, tally: Tally): Promise<void> {
  const cases = buildCases(oracle, schema, loadFixtures(spec.reference), {
    seed: spec.seed,
    scale: spec.scale,
    localTime: spec.kind === "local-time",
    only: matchesOnly(spec.only),
  });
  // Answered here and there in turn, a batch at a time, so that the two never
  // compete for the machine.
  for (let start = 0; start < cases.length; start += BATCH) {
    const batch = cases.slice(start, start + BATCH);
    const originals: Outcome[] = [];
    const changes: (Change | null)[] = [];
    for (const { op, args } of batch) {
      const answer = await oracle.answer(op, args);
      if (!answer) throw new Error(`the original has no ${op}`);
      originals.push(answer);
      changes.push(await changeOf(spec.reference, op, args, answer));
      if (spec.audit && intendedFor(op).length === 0 && compareOutcomes(answer, (await (await variant(spec.reference, [])).answer(op, args))!).length > 0)
        tally.result.violations.push(`an intended fix changes ${op}, which it does not name: ${JSON.stringify(args).slice(0, 200)}`);
    }
    const answers = await Promise.all(batch.map(({ op, args }) => probe.ask(op, args)));
    for (const [index, { op, args, source }] of batch.entries()) {
      let answer = answers[index];
      // Its process stopped on an earlier request in the batch; this one deserves its own go.
      while ("broken" in answer && answer.broken === "lost") answer = await probe.ask(op, args);
      tally.record(op, args, source, originals[index], answer, { change: changes[index] });
    }
  }
}

const describeSeen = (seen: SeenRequest[]): Wire =>
  seen.map(({ method, contentType, grpcWeb, message }) => {
    let request: Wire = "(not one whole message frame)";
    try {
      if (message) request = schema.describeRequest(message);
    } catch {
      request = "(not a Request)";
    }
    return { method, contentType, grpcWeb, request };
  });

async function runLive(spec: PartSpec, oracle: Oracle, probe: ProbeClient, tally: Tally): Promise<void> {
  const device = new FakeDevice(fakeReplies(schema, loadFixtures(spec.reference), spec.seed));
  await device.start();
  const closed = createServer();
  await new Promise<void>((resolve) => closed.listen(0, "127.0.0.1", resolve));
  const closedPort = (closed.address() as AddressInfo).port;
  await new Promise((resolve) => closed.close(resolve));

  try {
    const wants = matchesOnly(spec.only);
    for (const { op, target, scenario, rest, silent } of liveCases(spec.seed, spec.scale)) {
      if (!wants(op)) continue;
      const url = (caller: string) =>
        scenario.startsWith("closed~")
          ? `http://127.0.0.1:${closedPort}/${caller}/SpaceX.API.Device.Device/Handle`
          : device.url(caller, scenario, target);
      device.takeSeen();
      const original = (await oracle.answer(op, [target, url("original"), ...(rest as Wire[])]))!;
      const sentByOriginal = device.takeSeen();
      const change = FIXED_SCENARIOS.has(scenario.split("~")[0]) ? await changeOf(spec.reference, op, [target, url("unfixed"), ...(rest as Wire[])], original) : null;
      device.takeSeen();
      const args = [target, url("rust"), ...(rest as Wire[])];
      const answer = await probe.ask(op, args);
      // Anything sent late or twice still counts, so look again just after.
      if (silent) await new Promise((resolve) => setTimeout(resolve, 100));
      const sentByRust = device.takeSeen();
      const differences =
        "unsupported" in answer && sentByRust.length === 0
          ? []
          : compareValues(describeSeen(sentByOriginal), describeSeen(sentByRust), "sent");
      tally.record(op, args, "fixture", original, answer, { scenario: `${scenario.split("~")[0]} ${target}`, differences, change });
    }
    await new Promise((resolve) => setTimeout(resolve, 150));
    const stray = device.takeSeen();
    if (stray.length > 0) tally.result.violations.push(`${stray.length} request(s) arrived after the last call had been answered`);
  } finally {
    tally.result.violations.push(...device.violations);
    device.stop();
  }
}

async function main(spec: PartSpec): Promise<void> {
  const started = performance.now();
  // Compared through Intl, which knows some zones by an older name.
  const zoneName = (timeZone?: string) => new Intl.DateTimeFormat("en", { timeZone }).resolvedOptions().timeZone;
  if (zoneName() !== zoneName(spec.zone))
    throw new Error(`this process is not in ${spec.zone}`);
  const oracle = await loadOracle(spec.reference);
  schema = new Schema(oracle.protoset);
  const probe = new ProbeClient(spec.probe, process.env);
  const tally = new Tally(spec);
  try {
    if (spec.kind === "live") await runLive(spec, oracle, probe, tally);
    else await runPure(spec, oracle, probe, tally);
  } finally {
    tally.result.restarts = Math.max(0, probe.restarts);
    probe.stop();
  }
  tally.result.elapsedMs = Math.round(performance.now() - started);
  process.send!(tally.result, () => process.exit(0));
}

if (process.send) process.once("message", (spec) => {
  main(spec as PartSpec).catch((error: unknown) => {
    console.error(error);
    process.exit(1);
  });
});

