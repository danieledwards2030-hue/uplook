// A probe that answers with the original's own code. The validator must find
// nothing wrong with it, and must find every fault `--mutate` puts in.

import { createInterface } from "node:readline";
import { parseArgs } from "node:util";
import type { Outcome, Request } from "./codec.ts";
import { ANSWER_MUTATIONS, Mutator } from "./mutations.ts";
import { loadOracle } from "./oracle.ts";
import { referencePath } from "./paths.ts";
import { Schema } from "./schema.ts";

const { values } = parseArgs({
  options: { reference: { type: "string" }, mutate: { type: "string" }, log: { type: "string" } },
});
if (values.mutate && !(values.mutate in ANSWER_MUTATIONS)) throw new Error(`no mutation called ${values.mutate}`);
const oracle = await loadOracle(referencePath(values.reference));
const mutator = values.mutate ? new Mutator(values.mutate, values.log, new Schema(oracle.protoset)) : null;

for await (const line of createInterface({ input: process.stdin })) {
  const { id, op, args } = JSON.parse(line) as Request;
  let outcome: Outcome | null = await oracle.answer(op, args);
  if (mutator) outcome = await mutator.apply(op, args, outcome);
  const reply = outcome ?? { err: { kind: "unsupported" } };
  process.stdout.write(`${JSON.stringify({ id, ...reply })}\n`);
}
