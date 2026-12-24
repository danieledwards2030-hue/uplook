import { readFileSync } from "node:fs";
import { join } from "node:path";
import { LOCAL_TIME_OPS } from "../ops.ts";
import type { Oracle } from "../oracle.ts";
import { VALIDATOR_DIR } from "../paths.ts";
import type { Schema } from "../schema.ts";
import { Collector, type Case } from "./common.ts";
import { deviceCases } from "./devices.ts";
import { meterCases } from "./meters.ts";
import { outageCases } from "./outages.ts";
import { codecCases, framingCases, type Fixtures } from "./protocol.ts";
import { summaryCases } from "./summaries.ts";
import { energyFoldCases, telemetryCases } from "./telemetry.ts";

export interface CaseOptions {
  seed: string;
  scale: number;
  /** Local-time ops only, or everything but them. */
  localTime: boolean;
  only: (op: string) => boolean;
}

export function loadFixtures(reference: string): Fixtures {
  const read = (name: string) =>
    JSON.parse(readFileSync(join(reference, "schema", `sample-${name}.json`), "utf8")) as Record<string, unknown>;
  return { status: read("status"), history: read("history"), obstruction: read("obstruction") };
}

export function buildCases(oracle: Oracle, schema: Schema, fixtures: Fixtures, options: CaseOptions): Case[] {
  const wants = (op: string) => LOCAL_TIME_OPS.has(op) === options.localTime && options.only(op);
  const c = new Collector(oracle, { ...options, wants });
  const history = fixtures.history.dishGetHistory as Record<string, unknown>;
  telemetryCases(c, history);
  energyFoldCases(c, history);
  summaryCases(c);
  meterCases(c);
  deviceCases(c);
  outageCases(c);
  framingCases(c);
  codecCases(c, schema, fixtures);
  const mined = JSON.parse(readFileSync(join(VALIDATOR_DIR, "corpus", "mined.json"), "utf8")) as Omit<Case, "source">[];
  for (const { op, args } of mined) if (wants(op)) c.cases.push({ op, args, source: "mined" });
  return c.cases;
}
