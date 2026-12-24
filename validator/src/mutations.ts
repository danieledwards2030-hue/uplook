// Faults put in on purpose, to show that the validator finds them.
//
// ANSWER_MUTATIONS spoil correct answers on their way out, one kind of slip
// each. SOURCE_MUTATIONS change a line of the original's source, as a mistaken
// port would, and so test whether the cases reach that line at all.

import { appendFileSync } from "node:fs";
import type { Outcome, Wire } from "./codec.ts";
import { topLevelFields, unknownFields, type Schema } from "./schema.ts";
import { assertLoopback } from "./oracle.ts";
import { FORBIDDEN_FIELD } from "./ops.ts";

type WireObject = { [key: string]: Wire };
type Visit = (value: Wire, replace: (next: Wire) => void) => boolean;

const isPlain = (value: Wire): value is WireObject =>
  value !== null && typeof value === "object" && !Array.isArray(value) && value.$ === undefined;
const isTag = (value: Wire, tag: string): value is WireObject =>
  value !== null && typeof value === "object" && !Array.isArray(value) && value.$ === tag;

/** Offers every value in turn, outermost first, until one is changed. */
function changeFirst(root: Wire, visit: Visit): { changed: Wire } | null {
  const holder: { root: Wire } = { root: structuredClone(root) };
  const walk = (value: Wire, replace: (next: Wire) => void): boolean => {
    if (visit(value, replace)) return true;
    if (Array.isArray(value)) return value.some((item, index) => walk(item, (next) => (value[index] = next)));
    if (isTag(value, "map")) return walk(value.v, (next) => (value.v = next));
    if (isPlain(value)) return Object.entries(value).some(([key, item]) => walk(item, (next) => (value[key] = next)));
    return false;
  };
  return walk(holder.root, (next) => (holder.root = next)) ? { changed: holder.root } : null;
}

const same = (a: Wire, b: Wire): boolean => JSON.stringify(a) === JSON.stringify(b);

const onValue =
  (visit: Visit) =>
  (outcome: Outcome): Outcome | null => {
    if ("err" in outcome) return null;
    const result = changeFirst(outcome.ok, visit);
    return result && { ok: result.changed };
  };

/** Request.target_id, a plain string. */
const TARGET_ID = 13;
const TARGET_ID_TAG = [TARGET_ID * 8 + 2];

const onRequest =
  (change: (body: Uint8Array, schema: Schema) => Uint8Array | null) =>
  (outcome: Outcome, op: string, schema: Schema): Outcome | null => {
    if (op !== "device.encodeRequest" || "err" in outcome || !isTag(outcome.ok, "bytes")) return null;
    const body = new Uint8Array(Buffer.from(outcome.ok.v as string, "base64"));
    const next = change(body, schema);
    return next && !Buffer.from(next).equals(body) ? { ok: { $: "bytes", v: Buffer.from(next).toString("base64") } } : null;
  };

/** Each returns the spoiled answer, or null where there is nothing to spoil. */
export const ANSWER_MUTATIONS: Record<string, (outcome: Outcome, op: string, schema: Schema) => Outcome | null> = {
  "whole number off by one": onValue((value, replace) => {
    if (typeof value !== "number" || !Number.isSafeInteger(value) || !Number.isSafeInteger(value + 1)) return false;
    replace(value + 1);
    return true;
  }),
  "fraction off by one part in a hundred million": onValue((value, replace) => {
    if (typeof value !== "number" || Number.isInteger(value)) return false;
    const next = value * (1 + 1e-8);
    if (next === value) return false;
    replace(next);
    return true;
  }),
  "field dropped": onValue((value) => {
    if (!isPlain(value)) return false;
    const [key] = Object.keys(value);
    return key !== undefined && delete value[key];
  }),
  "null left out": onValue((value) => {
    if (!isPlain(value)) return false;
    const key = Object.keys(value).find((name) => value[name] === null);
    return key !== undefined && delete value[key];
  }),
  "absent sent as null": onValue((value) => {
    if (!isPlain(value)) return false;
    value.neverSet = null;
    return true;
  }),
  "undefined sent as null": onValue((value, replace) => {
    if (!isTag(value, "undefined")) return false;
    replace(null);
    return true;
  }),
  "NaN or infinity sent as null": onValue((value, replace) => {
    if (!isTag(value, "num")) return false;
    replace(null);
    return true;
  }),
  "true and false swapped": onValue((value, replace) => {
    if (typeof value !== "boolean") return false;
    replace(!value);
    return true;
  }),
  "enum or text swapped": onValue((value, replace) => {
    if (typeof value !== "string") return false;
    replace(value === "warning" ? "critical" : `${value}_`);
    return true;
  }),
  "number sent as text": onValue((value, replace) => {
    if (typeof value !== "number") return false;
    replace(String(value));
    return true;
  }),
  "list or map reordered": onValue((value) => {
    if (!Array.isArray(value)) return false;
    const reversed = [...value].reverse();
    if (same(value, reversed)) return false;
    value.reverse();
    return true;
  }),
  "last item lost": onValue((value) => Array.isArray(value) && value.length > 0 && value.pop() !== undefined),
  "last byte lost": onValue((value, replace) => {
    if (!isTag(value, "bytes") || value.v === "") return false;
    replace({ $: "bytes", v: Buffer.from(value.v as string, "base64").subarray(0, -1).toString("base64") });
    return true;
  }),
  "request with fields nobody knows": onRequest((body) => Buffer.concat([body, unknownFields()])),
  "request field sent twice": onRequest((body, schema) => {
    // Only the last of the two counts, so what the request says stays the same.
    const targetId = schema.encode(schema.request, { targetId: "x" });
    const said = topLevelFields(body) ?? [];
    return said.includes(TARGET_ID) ? Buffer.concat([targetId, body]) : null;
  }),
  "request with a default written out": onRequest((body) => (topLevelFields(body)?.includes(TARGET_ID) ? null : Buffer.concat([body, Uint8Array.from([...TARGET_ID_TAG, 0])]))),
  // The one change that is not a fault: it must go unreported.
  "request put another legal way": onRequest((body, schema) => schema.reworded(body)),
  "every answer wrong in some way": (outcome) => {
    if ("err" in outcome) return { ok: { $: "undefined" } };
    const result = changeFirst(outcome.ok, (value, replace) => {
      if (Array.isArray(value) || isPlain(value) || isTag(value, "map")) return false;
      if (typeof value === "number") replace(value + 1 === value ? 0 : value + 1);
      else if (typeof value === "boolean") replace(!value);
      else if (typeof value === "string") replace(`${value}_`);
      else replace(value === null ? 0 : null);
      return true;
    });
    return result ? { ok: result.changed } : { err: { kind: "error", message: "made up" } };
  },
  "error swallowed": (outcome) => ("err" in outcome ? { ok: { $: "undefined" } } : null),
  "answer turned into an error": (outcome) => ("ok" in outcome ? { err: { kind: "error", message: "made up" } } : null),
  "gRPC status off by one": (outcome) =>
    "err" in outcome && typeof outcome.err.grpcStatus === "number"
      ? { err: { ...outcome.err, grpcStatus: outcome.err.grpcStatus + 1 } }
      : null,
  "gRPC status left out": (outcome) =>
    "err" in outcome && outcome.err.grpcStatus !== undefined
      ? { err: { kind: "error", message: outcome.err.message ?? "" } }
      : null,
  // These act in Mutator.apply, on the wire or the process.
  "every call sent twice": () => null,
  "get_ping sent when asked to": () => null,
  "get_ping sent along with a status read": () => null,
  "stops half way": () => null,
  "nothing ported": () => null,
};

/** Answers that differ and are still right. */
export const HARMLESS_MUTATIONS = new Set(["request put another legal way"]);

/** Those that are judged by something other than a count per op. */
export const BEHAVIOUR_MUTATIONS = new Set([
  "every call sent twice",
  "get_ping sent when asked to",
  "get_ping sent along with a status read",
  "stops half way",
  "nothing ported",
]);

export class Mutator {
  private asked = 0;

  constructor(
    private readonly name: string,
    /** Where to note the op of each answer that was spoiled. */
    private readonly log: string | undefined,
    private readonly schema: Schema,
  ) {}

  async apply(op: string, args: Wire[], outcome: Outcome | null): Promise<Outcome | null> {
    this.asked += 1;
    switch (this.name) {
      case "nothing ported":
        return null;
      case "stops half way":
        if (this.asked === 100) process.exit(3);
        return outcome;
      case "every call sent twice":
        if (op.startsWith("live.") && op !== "live.rawField" && !String(args[1]).includes("/slow")) await this.resend(args, 1004);
        return outcome;
      case "get_ping sent when asked to":
        if (op === "live.rawField") await this.resend(args, FORBIDDEN_FIELD);
        return outcome;
      case "get_ping sent along with a status read":
        if (op === "live.getStatus") await this.resend(args, FORBIDDEN_FIELD);
        return outcome;
    }
    if (!outcome) return null;
    const spoiled = ANSWER_MUTATIONS[this.name](outcome, op, this.schema);
    if (spoiled && this.log) appendFileSync(this.log, `${op}\n`);
    return spoiled ?? outcome;
  }

  /** One extra request to the fake device named in a live case. */
  private async resend(args: Wire[], field: number): Promise<void> {
    const url = String(args[1]);
    assertLoopback(url);
    const tag = field * 8 + 2;
    const message = [(tag & 0x7f) | 0x80, tag >> 7, 0];
    await fetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/grpc-web+proto", "X-Grpc-Web": "1" },
      body: Uint8Array.from([0, 0, 0, 0, message.length, ...message]),
    })
      .then((reply) => reply.arrayBuffer())
      .catch(() => undefined);
  }
}

export interface SourceMutation {
  file: string;
  /** Must occur in the file exactly once. */
  find: string;
  replace: string;
  only: string;
}

const m = (file: string, find: string, replace: string, only = `${file.replace(/^.*\/|\.ts$/g, "")}.`): SourceMutation => ({ file, find, replace, only });

export const SOURCE_MUTATIONS: Record<string, SourceMutation> = {
  "leap seconds forgotten": m("telemetry.ts", "315_964_800 - 18", "315_964_800"),
  "ring buffer read one slot late": m("telemetry.ts", "absoluteCounter % arrayLength", "(absoluteCounter + 1) % arrayLength"),
  "ring buffer assumed full": m("telemetry.ts", "Math.min(newestCounter, arrayLength)", "arrayLength"),
  "zero latency kept as a reading": m("telemetry.ts", "Number.isFinite(latencyMs) && latencyMs > 0", "Number.isFinite(latencyMs)"),
  "outage prefix stripped before the event prefix": m("telemetry.ts", '.replace(/^OUTAGE_/, "")', '.replace(/_OUTAGE_/, "")'),
  "outage run one sample short": m("telemetry.ts", "recent.length < OUTAGE_SAMPLE_RUN", "recent.length < OUTAGE_SAMPLE_RUN - 1"),
  "missing drop rate read as unknown": m("telemetry.ts", "if (dropRate5M === undefined) return 100;", "if (dropRate5M === undefined) return null;"),
  "counter reset ignored": m("telemetry.ts", "cursor.counter > 0 && window.newestCounter >= cursor.counter", "cursor.counter > 0"),
  "retention cut-off exclusive": m("telemetry.ts", "sample.timestampMs >= cutoffMs", "sample.timestampMs > cutoffMs"),
  "minute rounded, not floored": m("energyBuckets.ts", "Math.floor(sample.timestampMs / 60_000)", "Math.round(sample.timestampMs / 60_000)"),
  "month in UTC": m("energyBuckets.ts", "const date = new Date(minuteSec * 1000);\n  date.setHours(0, 0, 0, 0);\n  date.setDate(1);", "const date = new Date(minuteSec * 1000);\n  date.setUTCHours(0, 0, 0, 0);\n  date.setUTCDate(1);"),
  "calendar day taken as 24 hours": m("energySummary.ts", 'if (spec.group === "calendarDay") cursor.setDate(cursor.getDate() + 1);\n  else if (spec.group === "calendarWeek") cursor.setDate(cursor.getDate() + 7);\n  else cursor.setMonth(cursor.getMonth() + 1);\n  return', 'if (spec.group === "calendarDay") cursor.setTime(cursor.getTime() + 86_400_000);\n  else if (spec.group === "calendarWeek") cursor.setDate(cursor.getDate() + 7);\n  else cursor.setMonth(cursor.getMonth() + 1);\n  return'),
  "weeks starting on Sunday": m("energySummary.ts", "(date.getDay() + 6) % 7; //", "date.getDay(); //"),
  "histogram edge inclusive": m("latencyBuckets.ts", "latencyMs < LATENCY_BIN_UPPER_EDGES_MS[i]", "latencyMs <= LATENCY_BIN_UPPER_EDGES_MS[i]"),
  "percentile not interpolated": m("latencySummary.ts", "lower + fraction * (upper - lower)", "upper"),
  "score truncated, not rounded": m("latencySummary.ts", "Math.round(Math.min(100, Math.max(0, score)))", "Math.floor(Math.min(100, Math.max(0, score)))"),
  "rates over the raw gap": m("throughputTracker.ts", "intervals * REFRESH_PERIOD_MS;", "pollGapMs;"),
  "minute rates kept to two places": m("clientHistory.ts", "Math.round(value * 1000) / 1000", "Math.round(value * 100) / 100"),
  "counter reset counted as nothing": m("clientTotals.ts", "return counter <= ceilingBytes ? counter : 0;", "return 0;"),
  "longest gap exclusive": m("clientTotals.ts", "atMs - state.lastPollMs <= this.maxGapMs", "atMs - state.lastPollMs < this.maxGapMs"),
  "closed months not kept": m("clientTotals.ts", "slice(-MONTHS_KEPT);\n      state", "slice(-1);\n      state"),
  "allowance reached only when passed": m("dataMeter.ts", "chargedBytes(rule, sharedUsage) >= rule.allocationBytes", "chargedBytes(rule, sharedUsage) > rule.allocationBytes"),
  "short months not clamped": m("dataMeter.ts", "date.setDate(Math.min(day, lastDay));", "date.setDate(day);"),
  "alert held a millisecond longer": m("dataMeter.ts", "nowMs - rule.reachedAtMs >= METER_ALERT_HOLD_MS", "nowMs - rule.reachedAtMs > METER_ALERT_HOLD_MS"),
  "group message for a lone device": m("dataMeterAlert.ts", "announcesAsGroup(rule) && options.groupName !== undefined", "options.groupName !== undefined"),
  "window end inclusive": m("schedule.ts", "atMs >= startMs && atMs < endMs", "atMs >= startMs && atMs <= endMs"),
  "yesterday's window forgotten": m("schedule.ts", "for (const dayOffset of [0, -1])", "for (const dayOffset of [0])"),
  "schedule minutes added to midnight": m("schedule.ts", "return new Date(day.getFullYear(), day.getMonth(), day.getDate(), 0, minute).getTime();", "return dayStartMs + minute * 60_000;"),
  "override ignored": m("devicePause.ts", "if (pause?.overridden) return false;", ""),
  "running countdown restarted": m("deviceGroup.ts", "return running ? countdownStartMs(running) : nowMs;", "return nowMs;"),
  "leading zeros allowed": m("ipAddress.ts", 'if (octet.length > 1 && octet.startsWith("0")) return false;', ""),
  "router seen a minute ago still fresh": m("routerPresence.ts", "nowMs - seenMs < LAST_SEEN_MS", "nowMs - seenMs <= LAST_SEEN_MS"),
  "network name measured in characters": m("routerNetworks.ts", "new TextEncoder().encode(trimmed).length", "trimmed.length", "routerNetworks."),
  "interface names sent back": m("routerNetworks.ts", "const { bssid: _bssid, ifaceName: _ifaceName, ...kept } = set;", "const { bssid: _bssid, ...kept } = set;"),
  "VLAN ten above, not a hundred": m("routerNetworks.ts", "Math.max(100, ...vlans) + 100", "Math.max(100, ...vlans) + 10"),
  "five DNS servers allowed": m("routerConfigUpdate.ts", "nameservers.length > MAX_NAMESERVERS", "nameservers.length > MAX_NAMESERVERS + 1"),
  "pause removes other schedules": m("routerClientUpdate.ts", "(schedule) => schedule.groupId !== PERMANENT_GROUP", "() => false"),
  "outage match without its tolerance": m("postmortem.ts", "startMs,\n        endMs,\n        MATCH_TOLERANCE_MS,", "startMs,\n        endMs,\n        0,"),
  "reports from half a minute of samples": m("postmortem.ts", "MIN_SAMPLE_COVERAGE_SECONDS = 60", "MIN_SAMPLE_COVERAGE_SECONDS = 59"),
  "planned sleep counted as an outage": m("uptimeSummary.ts", '"SLEEPING", ', ""),
  "degraded day limit exclusive": m("uptimeSummary.ts", "outageMs <= DEGRADED_LIMIT_MS", "outageMs < DEGRADED_LIMIT_MS"),
  "advisory above warning": m("alertDefinitions.ts", "critical: 0, warning: 1, advisory: 2", "critical: 0, warning: 2, advisory: 1", "alert"),
  "one alert's severity changed": m("alertDefinitions.ts", 'firing: "alerts.system.historianDown.firing",\n    severity: "warning"', 'firing: "alerts.system.historianDown.firing",\n    severity: "critical"', "alert"),
  "latched Ethernet flag believed": m("alertEngine.ts", "if ((ethSpeedMbps ?? 0) <= 0) return checks;", "return checks;"),
  "alerts cleared by silence": m("alertEngine.ts", '[...this.heldFor("dish"), firing', "[firing"),
  "throttle window inclusive": m("alertNotification.ts", "nowMs - lastSentAt < this.windowMs", "nowMs - lastSentAt <= this.windowMs"),
  "half of the private IPv6 range left out": m("routerEndpoint.ts", "(first & 0xfe00) === 0xfc00", "(first & 0xff00) === 0xfc00"),
  "frame length read little-endian": m("grpcWeb.ts", "0,\n      false,\n    );\n    const framePayload", "0,\n      true,\n    );\n    const framePayload", "grpcWeb."),
  "first message kept, not the last": m("grpcWeb.ts", "responseMessage = framePayload;", "responseMessage ??= framePayload;", "grpcWeb."),
  "trailer names case-sensitive": m("grpcWeb.ts", ".trim().toLowerCase()", ".trim()", "grpcWeb."),
  "HTTP 403 reported as unknown": m("grpcWeb.ts", " || httpResponse.status === 403", "", "grpcWeb."),
  "wrong request field for the location": m("dishClient.ts", "getLocation: 1017", "getLocation: 1016", "live."),
  "unstow sent as stow": m("dishClient.ts", "unstow ? [0x08, 0x01] : []", "[]", "live."),
  "wrong part of the reply read": m("dishClient.ts", "abortSignal)).wifiGetStatus ?? {}", "abortSignal)).dishGetStatus ?? {}", "live."),
  "one-minute rate preferred": m("dishClient.ts", "finiteMbps(stats?.throughputMbpsLast15sAvg) ??", "", "dishClient."),
};
