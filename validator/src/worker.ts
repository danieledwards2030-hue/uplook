// One part of a run, in a process of its own so that TZ can be its own.

import { createServer } from "node:net";
import type { AddressInfo } from "node:net";
import { buildCases, loadFixtures } from "./cases/index.ts";
import { fakeReplies, liveCases } from "./cases/protocol.ts";
import type { Outcome, Wire } from "./codec.ts";
import { compareOutcomes, compareValues, type Difference } from "./compare.ts";
import { FakeDevice, type SeenRequest } from "./fakeDevice.ts";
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
}

export interface Failure {
  op: string;
  zone: string;
  source: string;
  scenario?: string;
  differences: Difference[];
  request: { op: string; args: Wire[] };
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
    this.result = { spec, ops: {}, failures: [], otherWords: 0, violations: [], restarts: 0, elapsedMs: 0 };
  }

  record(op: string, args: Wire[], source: string, original: Outcome, answer: Answer, extra: { scenario?: string; differences?: Difference[] } = {}): void {
    const { ops, failures, spec } = this.result;
    const count = (ops[op] ??= { pass: 0, fail: 0, notPorted: 0, refused: 0, sources: {} });
    count.sources[source] = (count.sources[source] ?? 0) + 1;
    if ("err" in original) count.refused += 1;
    const sent = extra.differences ?? [];
    // Saying "unsupported" is no excuse for having sent something it should not have.
    if ("unsupported" in answer && sent.length === 0) return void (count.notPorted += 1);
    const differences =
      "unsupported" in answer
        ? sent
        : "broken" in answer
          ? [{ path: "probe", original: "an answer", rust: answer.broken }]
          : [...this.judge(op, original, answer), ...sent];
    if (differences.length === 0) {
      count.pass += 1;
      return;
    }
    count.fail += 1;
    if (failures.filter((failure) => failure.op === op).length < FAILURES_KEPT_PER_OP)
      failures.push({ op, zone: spec.zone, source, scenario: extra.scenario, differences, request: { op, args } });
  }

  private judge(op: string, original: Outcome, answer: Outcome): Difference[] {
    if ("err" in original && "err" in answer && original.err.key && !(answer.err.message ?? "").includes(original.err.key))
      this.result.otherWords += 1;
    if (op === "device.encodeRequest" && "ok" in original && "ok" in answer) return requestDifferences(original.ok, answer.ok);
    return compareOutcomes(original, answer);
  }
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
    for (const { op, args } of batch) {
      const answer = await oracle.answer(op, args);
      if (!answer) throw new Error(`the original has no ${op}`);
      originals.push(answer);
    }
    const answers = await Promise.all(batch.map(({ op, args }) => probe.ask(op, args)));
    for (const [index, { op, args, source }] of batch.entries()) {
      let answer = answers[index];
      // Its process stopped on an earlier request in the batch; this one deserves its own go.
      while ("broken" in answer && answer.broken === "lost") answer = await probe.ask(op, args);
      tally.record(op, args, source, originals[index], answer);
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
      const args = [target, url("rust"), ...(rest as Wire[])];
      const answer = await probe.ask(op, args);
      // Anything sent late or twice still counts, so look again just after.
      if (silent) await new Promise((resolve) => setTimeout(resolve, 100));
      const sentByRust = device.takeSeen();
      const differences =
        "unsupported" in answer && sentByRust.length === 0
          ? []
          : compareValues(describeSeen(sentByOriginal), describeSeen(sentByRust), "sent");
      tally.record(op, args, "fixture", original, answer, { scenario: `${scenario.split("~")[0]} ${target}`, differences });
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

