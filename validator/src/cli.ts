import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { parseArgs } from "node:util";
import { INTENDED } from "./intended.ts";
import { UNCOVERED } from "./ops.ts";
import { referencePath, VALIDATOR_DIR } from "./paths.ts";
import { run, unaccountedExports, type RunResult } from "./run.ts";

const USAGE = `Compares uplook-probe with the original app. See README.md.

  npm start -- [options]
  --probe <command>      the probe to check (default ../target/release/uplook-probe; also UPLOOK_PROBE)
  --reference <path>     the original app (default .reference; also DISHYLINK_REFERENCE)
  --only <op,...>        only ops starting with these, such as telemetry. or live.getStatus
  --seed <text>          repeat the random cases of an earlier run
  --scale <number>       more or fewer random cases (default 1)
  --strict               fail when anything is not ported
  --json <path>          where to write the report (default out/report.json)`;

const { values } = parseArgs({
  options: {
    probe: { type: "string" },
    reference: { type: "string" },
    only: { type: "string", multiple: true },
    seed: { type: "string" },
    scale: { type: "string", default: "1" },
    strict: { type: "boolean", default: false },
    json: { type: "string" },
    help: { type: "boolean", short: "h", default: false },
  },
});
if (values.help) {
  console.log(USAGE);
  process.exit(0);
}

const cannotRun = (why: string): never => {
  console.error(why);
  process.exit(2);
};

/** Splits on spaces, keeping "quoted parts" whole. */
export const splitCommand = (text: string): string[] =>
  (text.match(/"[^"]*"|'[^']*'|\S+/g) ?? []).map((part) => part.replace(/^(["'])(.*)\1$/, "$2"));

const probe = splitCommand(values.probe ?? process.env.UPLOOK_PROBE ?? "../target/release/uplook-probe");
if (probe.length === 0) cannotRun("--probe is empty");
if (probe[0].includes("/")) {
  probe[0] = resolve(VALIDATOR_DIR, probe[0]);
  if (!existsSync(probe[0]))
    cannotRun(`No probe at ${probe[0]}. Build it with "cargo build --release -p uplook-probe", or pass --probe.`);
}
const reference = referencePath(values.reference);
const seed = values.seed ?? Date.now().toString(36);
const scale = Number(values.scale);
if (!(scale > 0)) cannotRun("--scale needs a number above zero");
const only = (values.only ?? []).flatMap((text) => text.split(",")).map((text) => text.trim()).filter(Boolean);

console.log(`Probe      ${probe.join(" ")}\nReference  ${reference}\nSeed       ${seed}${scale === 1 ? "" : `  (scale ${scale})`}\n`);
const started = performance.now();
let result: RunResult;
try {
  result = await run({ reference, probe, seed, scale, only });
} catch (error) {
  cannotRun((error as Error).message);
  throw error;
}

const ops = Object.entries(result.ops).sort(([a], [b]) => (a < b ? -1 : 1));
const width = Math.max(10, ...ops.map(([op]) => op.length));
console.log(`${"op".padEnd(width)}   pass   fail  not ported`);
const number = (value: number, size: number) => (value === 0 ? "-" : String(value)).padStart(size);
for (const [op, count] of ops)
  console.log(`${op.padEnd(width)} ${number(count.pass, 6)} ${number(count.fail, 6)} ${number(count.notPorted, 11)}${count.fail ? "  <-- differs" : ""}`);

const SHOWN_PER_OP = 3;
const shown = new Map<string, number>();
for (const failure of result.failures) {
  const count = shown.get(failure.op) ?? 0;
  shown.set(failure.op, count + 1);
  if (count >= SHOWN_PER_OP) continue;
  const args = JSON.stringify(failure.request.args);
  console.log(`\n${failure.op}  [${failure.source}${failure.scenario ? `, ${failure.scenario}` : ""}, TZ ${failure.zone}]`);
  console.log(`  args      ${args.length > 300 ? `${args.slice(0, 300)}… (whole request in the report)` : args}`);
  if (failure.intended) console.log(`  intended  ${failure.intended.join(", ")}: ${failure.unfixed ? "the answer is still the original's, without the fix" : "neither the fix nor the original's answer"}`);
  for (const difference of failure.differences)
    console.log(`  at ${difference.path}\n    ${failure.intended ? "expected" : "original"}  ${difference.original}\n    rust      ${difference.rust}`);
}

const total = (pick: "pass" | "fail" | "notPorted") => ops.reduce((sum, [, count]) => sum + count[pick], 0);
const [pass, fail, notPorted] = [total("pass"), total("fail"), total("notPorted")];
const opsWhere = (test: (count: RunResult["ops"][string]) => boolean) => ops.filter(([, count]) => test(count)).length;
const unaccounted = only.length === 0 ? await unaccountedExports(reference, new Set(ops.map(([op]) => op))) : [];

const intended = INTENDED.map(({ id, rule }) => ({ id, rule, ...result.intended[id] }));
const reached = intended.filter(({ followed, unfixed, wrong, notPorted: missing }) => followed + unfixed + wrong + missing > 0);
if (reached.length > 0) {
  console.log("\nIntended differences from the original: cases where the fix changes the answer");
  console.log(`${"".padEnd(width)}  fixed  not fixed  wrong  not ported`);
  for (const { id, followed, unfixed, wrong, notPorted: missing } of reached)
    console.log(`${id.padEnd(width)} ${number(followed, 6)} ${number(unfixed, 10)} ${number(wrong, 6)} ${number(missing, 11)}`);
}

const reasons: string[] = [];
if (result.violations.length > 0) reasons.push("something was sent that must never be");
if (fail > 0) reasons.push(`${fail} cases differ`);
if (unaccounted.length > 0) reasons.push("the original exports ops nobody has accounted for");
// Cases that never get past an error check only the error. get_ping is meant to be refused.
const hollow = ops.filter(([op, count]) => op !== "live.rawField" && count.refused > 1 && count.refused === count.pass + count.fail + count.notPorted).map(([op]) => op);
if (hollow.length > 0) reasons.push(`the original refuses every case for ${hollow.join(", ")}, so they prove nothing`);
const unreached = intended.filter((item) => !reached.includes(item)).map(({ id }) => id);
if (only.length === 0 && unreached.length > 0) reasons.push(`no case reaches ${unreached.join(", ")}`);
if (pass + fail === 0) reasons.push("nothing was compared");
if (values.strict && notPorted > 0) reasons.push("--strict, and not everything is ported");

for (const violation of result.violations) console.log(`\n!! HARDWARE SAFETY: ${violation}`);
if (unaccounted.length > 0) console.log(`\nNeither covered nor listed as uncovered: ${unaccounted.join(", ")}`);
console.log(`
Cases       ${pass} pass, ${fail} fail, ${notPorted} not ported
Ops         ${opsWhere((count) => count.pass > 0 && count.fail === 0 && count.notPorted === 0)} match, ${opsWhere((count) => count.fail > 0)} differ, ${opsWhere((count) => count.notPorted > 0)} not (wholly) ported
Uncovered   ${Object.keys(UNCOVERED).length} exports the protocol cannot reach (listed in the report)`);
if (result.otherWords > 0)
  console.log(`Wording     ${result.otherWords} failures match but the message lacks the original's catalog key (not compared)`);
if (result.restarts > 0) console.log(`Restarts    the probe stopped and was started again ${result.restarts} times`);
console.log(`Time        ${((performance.now() - started) / 1000).toFixed(1)} s`);

const out = values.json ? resolve(values.json) : resolve(VALIDATOR_DIR, "out", "report.json");
mkdirSync(resolve(out, ".."), { recursive: true });
writeFileSync(
  out,
  `${JSON.stringify(
    {
      ok: reasons.length === 0, reasons, seed, scale, only, probe, reference,
      totals: { pass, fail, notPorted },
      intended, ops: result.ops, violations: result.violations, unaccounted, uncovered: UNCOVERED, otherWords: result.otherWords,
      parts: result.parts.map(({ spec, elapsedMs, restarts }) => ({ kind: spec.kind, zone: spec.zone, elapsedMs, restarts })),
      failures: result.failures,
    },
    null,
    1,
  )}\n`,
);
console.log(`Report      ${out}`);
console.log(reasons.length === 0 ? "\nOK" : `\nFAILED: ${reasons.join("; ")}\nRepeat with --seed ${seed}`);
process.exit(reasons.length === 0 ? 0 : 1);
