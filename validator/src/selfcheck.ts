// Shows that a clean run means something: a probe built on the original itself
// must pass every case, and every fault put into it must be found.

import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { ANSWER_MUTATIONS, BEHAVIOUR_MUTATIONS, HARMLESS_MUTATIONS, SOURCE_MUTATIONS } from "./mutations.ts";
import { INTENDED } from "./intended.ts";
import { referencePath, VALIDATOR_DIR } from "./paths.ts";
import { run, tsxArguments, type RunOptions, type RunResult } from "./run.ts";

const { values } = parseArgs({
  options: {
    reference: { type: "string" },
    seed: { type: "string", default: "selfcheck" },
    only: { type: "string" },
  },
});
const reference = referencePath(values.reference);
const probe = (...extra: string[]) => [process.execPath, ...tsxArguments, join(VALIDATOR_DIR, "src", "probe.ts"), ...extra];
mkdirSync(join(VALIDATOR_DIR, "out"), { recursive: true });
const scratch = mkdtempSync(join(VALIDATOR_DIR, "out", "selfcheck-"));

const sum = (result: RunResult, pick: "pass" | "fail" | "notPorted") => Object.values(result.ops).reduce((total, count) => total + count[pick], 0);
const go = (options: Partial<RunOptions> & { probe: string[] }) => run({ reference, seed: values.seed, scale: 1, only: [], ...options });

let bad = 0;
const say = (good: boolean, name: string, detail: string) => {
  if (!good) bad += 1;
  console.log(`${good ? "ok     " : "MISSED "} ${name.padEnd(54)} ${detail}`);
};
const wanted = (name: string) => !values.only || name.includes(values.only);
const started = performance.now();

if (wanted("clean")) {
  const clean = await go({ probe: probe("--reference", reference), audit: true });
  const [pass, fail, notPorted] = [sum(clean, "pass"), sum(clean, "fail"), sum(clean, "notPorted")];
  say(fail + notPorted + clean.violations.length === 0 && pass > 0, "the original and its intended fixes against themselves", `${pass} pass, ${fail} fail, ${notPorted} not ported, ${Object.keys(clean.ops).length} ops`);
  for (const violation of clean.violations.slice(0, 5)) console.log(violation);
  for (const failure of clean.failures.slice(0, 10)) console.log(JSON.stringify(failure).slice(0, 1_500));
}

console.log("\nIntended fixes left out, one at a time: each case that turns on it must be reported, and no other");
for (const { id, ops } of INTENDED) {
  if (!wanted(id)) continue;
  const result = await go({ probe: probe("--reference", reference, "--without", id), only: ops.map((op) => (op.endsWith(".") ? op : `${op}$`)) });
  const { followed, unfixed, wrong } = result.intended[id];
  const fail = sum(result, "fail");
  // A reply can need two fixes; without one of them it is neither fixed nor the original's.
  say(unfixed > 0 && followed === 0 && fail === unfixed + wrong, `without ${id}`, `${fail} of ${followed + unfixed + wrong} found, ${unfixed} of them named as the original's answer`);
}

console.log("\nSpoiled answers: every one of them must be reported, op by op");
for (const [index, name] of Object.keys(ANSWER_MUTATIONS).entries()) {
  if (!wanted(name)) continue;
  const log = join(scratch, `spoiled-${index}.log`);
  writeFileSync(log, "");
  const live = name.startsWith("get_ping") || name === "every call sent twice";
  const result = await go({
    probe: probe("--reference", reference, "--mutate", name, "--log", log),
    // One zone and fewer random cases are plenty to catch a slip in every answer.
    zones: ["America/New_York"],
    scale: 0.25,
    only: live ? ["live."] : [],
  });
  if (name === "nothing ported") say(sum(result, "pass") + sum(result, "fail") === 0 && sum(result, "notPorted") > 0, name, `${sum(result, "notPorted")} not ported, none passed`);
  else if (name === "stops half way") say(sum(result, "fail") > 0 && result.restarts > 0, name, `${sum(result, "fail")} fail, probe started again ${result.restarts} times`);
  else if (name.startsWith("get_ping")) say(result.violations.length > 0, name, `${result.violations.length} safety violations, ${sum(result, "fail")} fail`);
  else if (BEHAVIOUR_MUTATIONS.has(name)) say(sum(result, "fail") > 400, name, `${sum(result, "fail")} fail`);
  else {
    const spoiled = Map.groupBy(readFileSync(log, "utf8").split("\n").filter(Boolean), (op) => op);
    if (HARMLESS_MUTATIONS.has(name)) {
      say(spoiled.size > 0 && sum(result, "fail") === 0, name, `${sum(result, "fail")} of ${[...spoiled.values()].flat().length} reported, as it should be`);
      continue;
    }
    const missed = [...spoiled].filter(([op, times]) => result.ops[op].fail !== times.length).map(([op, times]) => `${op} ${result.ops[op].fail}/${times.length}`);
    const count = [...spoiled.values()].reduce((total, times) => total + times.length, 0);
    say(count > 0 && missed.length === 0 && sum(result, "fail") === count, name, `${sum(result, "fail")} of ${count} found, over ${spoiled.size} ops${missed.length ? `; short: ${missed.slice(0, 4).join(", ")}` : ""}`);
  }
}

console.log("\nMistaken ports: one line of the original changed, at least one case must differ");
for (const [index, [name, { file, find, replace, only }]] of Object.entries(SOURCE_MUTATIONS).entries()) {
  if (!wanted(name)) continue;
  const mutant = join(scratch, `source-${index}`);
  cpSync(join(reference, "core"), join(mutant, "core"), { recursive: true });
  symlinkSync(join(reference, "public"), join(mutant, "public"));
  if (existsSync(join(reference, "node_modules"))) symlinkSync(join(reference, "node_modules"), join(mutant, "node_modules"));
  const path = join(mutant, "core", file);
  const source = readFileSync(path, "utf8");
  const times = source.split(find).length - 1;
  if (times !== 1) {
    say(false, name, `the line to change is in ${file} ${times} times`);
    continue;
  }
  writeFileSync(path, source.replace(find, () => replace));
  const result = await go({ probe: probe("--reference", mutant), only: [only] });
  const ops = Object.entries(result.ops).filter(([, count]) => count.fail > 0).map(([op]) => op);
  say(ops.length > 0, name, `${sum(result, "fail")} fail in ${ops.slice(0, 2).join(", ")}${ops.length > 2 ? ` and ${ops.length - 2} more` : ""}`);
}

console.log(`\n${bad === 0 ? "Self-check passed" : `Self-check FAILED: ${bad} missed`} in ${((performance.now() - started) / 1000).toFixed(0)} s`);
process.exit(bad === 0 ? 0 : 1);
