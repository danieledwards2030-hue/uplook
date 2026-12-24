// Where the rewrite is meant to differ from the original: bugs it fixes.
//
// Each fix is the smallest edit to the original's own source that states the
// rule. It is applied to a copy as it is loaded, never to the files, so the
// expected answer still comes from running the original's code. Anything not
// here must match the original exactly.

import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { basename } from "node:path";
import { fileURLToPath } from "node:url";
import { transformSync } from "esbuild";

export interface IntendedDifference {
  id: string;
  /** What the rewrite does instead. */
  rule: string;
  /** The ops whose answers it changes. The self-check fails if it reaches another. */
  ops: string[];
  file: string;
  /** [the original's text, which must occur exactly once, and its replacement] */
  edits: [find: string, replace: string][];
}

const zeroForNaN = (field: string): [string, string] => [
  `history.${field}?.[ringIndex] ?? 0,`,
  `history.${field}?.[ringIndex] === "NaN" ? 0 : (history.${field}?.[ringIndex] ?? 0),`,
];
const daysAfter = (from: string, days: string) => `startOfDay(new Date(${from}).setDate(new Date(${from}).getDate() ${days}))`;

export const INTENDED: IntendedDifference[] = [
  {
    id: "grpc-message-undecodable",
    rule: "a grpc-message that is not valid percent-encoding is kept as sent, and the status counts",
    ops: ["grpcWeb.decodeReply", "live."],
    file: "grpcWeb.ts",
    edits: [
      [
        'if (key === "grpc-message") message = decodeURIComponent(value);',
        'if (key === "grpc-message") try { message = decodeURIComponent(value); } catch { message = value; }',
      ],
    ],
  },
  {
    id: "message-frame-cut-short",
    rule: "a message frame longer than what is left of the body fails with gRPC status 2",
    ops: ["grpcWeb.decodeReply", "live."],
    file: "grpcWeb.ts",
    edits: [
      [
        "readOffset += 5 + frameLength;",
        'readOffset += 5 + frameLength;\nif (frameFlag === MESSAGE_FRAME && readOffset > body.length) throw new GrpcWebError(2, "message frame cut short");',
      ],
    ],
  },
  {
    id: "calendar-days-and-weeks",
    rule: "daily and weekly periods run from one local start of day to another, not for a fixed number of hours",
    ops: [
      "dataMeter.periodBounds", "dataMeter.evaluateMeters", "dataMeter.createRule", "dataMeter.upsertRule",
      "dataMeter.restartCycle", "deviceGroup.projectGroupRules",
    ],
    file: "dataMeter.ts",
    edits: [
      ["return { startMs, endMs: startMs + DAY_MS };", `return { startMs, endMs: ${daysAfter("startMs", "+ 1")} };`],
      ["const startMs = today - back * DAY_MS;", `const startMs = ${daysAfter("today", "- back")};`],
      ["return { startMs, endMs: startMs + 7 * DAY_MS };", `return { startMs, endMs: ${daysAfter("startMs", "+ 7")} };`],
    ],
  },
  {
    id: "ipv6-too-many-groups",
    rule: 'more than eight groups around "::" is not an address',
    ops: [
      "ipAddress.expandIpv6", "ipAddress.normalizeIpAddress", "dishEndpoint.dishOriginFrom", "dishEndpoint.dishHandleUrlFrom",
      "routerEndpoint.routerAddressesFrom", "routerEndpoint.routerOriginsFrom",
    ],
    file: "ipAddress.ts",
    edits: [["  const full =\n", "  if (left.length + right.length > 8) return null;\n  const full =\n"]],
  },
  {
    id: "schedule-blank-numbers",
    rule: "a blank weekday, start or end in a timetable parameter is not a number, rather than zero",
    ops: ["schedule.parseScheduleParam"],
    file: "schedule.ts",
    edits: [
      ["const startMinute = Number(start);", "const startMinute = Number(start?.trim() || NaN);"],
      ["const endMinute = Number(end);", "const endMinute = Number(end?.trim() || NaN);"],
      ["[...weekdayPart].map(Number)", '[...weekdayPart].filter((character) => character.trim() !== "").map(Number)'],
    ],
  },
  {
    id: "history-nan",
    rule: '"NaN" for power, throughput or drop rate reads as 0, like a missing reading',
    ops: ["telemetry.decodeHistoryWindow", "telemetry.TelemetryAccumulator"],
    file: "telemetry.ts",
    edits: [zeroForNaN("popPingDropRate"), zeroForNaN("downlinkThroughputBps"), zeroForNaN("uplinkThroughputBps"), zeroForNaN("powerIn")],
  },
  {
    id: "adopted-entry-moves",
    rule: "an adopted entry moves from the key it is filed under, which need not be its own and becomes an alias; no other entry is touched",
    ops: ["clientTotals.ClientTotalsCore"],
    file: "clientTotals.ts",
    edits: [
      [
        "this.states.delete(previousKey);",
        "const filedUnder = [...this.states].find(([, state]) => state === orphan)![0];\nthis.states.delete(filedUnder);",
      ],
      [
        "      this.aliases.set(previousKey, key);\n    }\n",
        `      this.aliases.set(previousKey, key);
    }
    if (filedUnder !== previousKey) {
      for (const [alias, target] of this.aliases) if (target === filedUnder) this.aliases.set(alias, key);
      this.aliases.set(filedUnder, key);
    }
`,
      ],
    ],
  },
];

export const ALL_FIXES = INTENDED.map(({ id }) => id);

/** The differences that may show in an op. */
export const intendedFor = (op: string): string[] =>
  INTENDED.filter(({ ops }) => ops.some((name) => (name.endsWith(".") ? op.startsWith(name) : op === name))).map(({ id }) => id);

// ── Loading the original with some of them applied ─────────────────────────

const MARK = "intended";

/** The address under which a module is the original with these fixes in it. */
export const withFixes = (url: string, fixes: string[]): string => (fixes.length === 0 ? url : `${url}?${MARK}=${[...fixes].sort().join(",")}`);

const markOf = (url: string | undefined): string | null => (url?.startsWith("file:") ? new URL(url).searchParams.get(MARK) : null);

function patched(path: string, fixes: string[]): string | null {
  const edits = INTENDED.filter(({ id, file }) => fixes.includes(id) && file === basename(path)).flatMap(({ id, edits }) => edits.map((edit) => ({ id, edit })));
  if (edits.length === 0) return null;
  let source = readFileSync(path, "utf8");
  for (const { id, edit: [find, replace] } of edits) {
    const times = source.split(find).length - 1;
    if (times !== 1) throw new Error(`cannot apply ${id}: its place in ${basename(path)} was found ${times} times`);
    source = source.replace(find, () => replace);
  }
  return transformSync(source, { loader: "ts", format: "esm", target: "node22", sourcefile: path }).code;
}

registerHooks({
  resolve(specifier, context, next) {
    const mark = markOf(context.parentURL);
    const found = next(specifier, context);
    // What a patched copy imports of the original has to be patched alike.
    if (mark && found.url.startsWith("file:") && /\/core\/[^?]*\.ts$/.test(found.url)) return { ...found, url: `${found.url}?${MARK}=${mark}` };
    return found;
  },
  load(url, context, next) {
    const mark = markOf(url);
    const source = mark && patched(fileURLToPath(url), mark.split(","));
    return source ? { format: "module", source, shortCircuit: true } : next(url, context);
  },
});
