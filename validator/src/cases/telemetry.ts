import type { Rng } from "../rng.ts";
import {
  Collector,
  DAY,
  latency,
  MINUTE,
  minuteBucket,
  sample,
  sampleRun,
  SECOND,
  type Sample,
} from "./common.ts";

const CAUSES = [
  "NO_PINGS", "NO_DOWNLINK", "NO_SATS", "NO_SCHEDULE", "UNKNOWN", "OBSTRUCTED",
  "THERMAL_SHUTDOWN", "RAIN_SNR_PERSISTENTLY_LOW", "WEAK_SIGNAL_FROM_WEATHER", "BOOTING",
  "SKY_SEARCH", "ACTUATOR_ACTIVITY", "STOWED", "SLEEPING", "CABLE_TEST", "INHIBIT_RF",
  "ROUTER_POWER_CYCLE", "CLIENT_SWITCHING_BAND", "ETH_NO_LINK", "ROUTER_POP_IPV4_PING_DROP",
  "ROUTER_POP_IPV6_PING_DROP", "ROUTER_DISH_PING_DROP", "HIGH_DOWNLINK_PACKET_LOSS",
  "CLIENT_SWITCHING_UPSTREAM_MAC", "ROUTER_PUBLIC_IPV4_CHANGE",
];
const AWKWARD_CAUSES = [
  "", " ", "No pings", "no-pings", "  no \t pings ", "No - pings", "NO__PINGS", "SOMETHING_NEW",
  "EVENT_REASON_OUTAGE_NO_PINGS", "EVENT_REASON_UT_ALERT_ETH_NO_LINK", "EVENT_REASON_UNKNOWN",
  "EVENT_REASON_OUTAGE_SOMETHING_NEW", "OUTAGE_SOMETHING_NEW", "OUTAGE_NO_SATS", "event_reason_outage_booting",
  "Event reason outage booting", " EVENT_REASON_OUTAGE_NEW", "UT_ALERT_OUTAGE_NO_PINGS", "OUTAGE_UT_ALERT_ETH_NO_LINK",
  "EVENT_REASON_EVENT_REASON_NO_PINGS", "OUTAGE_OUTAGE_NO_PINGS", "OUTAGE", "OUTAGE_", "EVENT_REASON_",
  "EVENT_REASON", "NO_OUTAGE_PINGS", "straße", "no\u00a0pings", "no\npings", "Thermal shutdown",
  "Rain SNR persistently low", "-no-pings-", "constructor", "42",
];

export function cause(rng: Rng): string {
  const token = rng.pick(CAUSES);
  if (rng.chance(0.4)) return token;
  if (rng.chance(0.2)) return rng.pick(AWKWARD_CAUSES);
  const prefix = rng.pick(["", "OUTAGE_", "EVENT_REASON_", "EVENT_REASON_OUTAGE_", "EVENT_REASON_UT_ALERT_"]);
  const text = prefix + token;
  return rng.chance(0.3) ? text.toLowerCase().replaceAll("_", rng.pick([" ", "-", "  ", " - "])) : text;
}

const SEVERITIES = ["EVENT_SEVERITY_CRITICAL", "EVENT_SEVERITY_WARNING", "EVENT_SEVERITY_ADVISORY", "EVENT_SEVERITY_UNKNOWN", "CRITICAL"];

const ns = (rng: Rng, ms: number): string => String(BigInt(ms) * 1_000_000n + BigInt(rng.int(0, 999_999)));

function eventJson(rng: Rng, atMs: number): Record<string, unknown> {
  return {
    ...rng.maybe(0.9, "severity", rng.pick(SEVERITIES)),
    ...rng.maybe(0.93, "reason", cause(rng)),
    ...rng.maybe(0.93, "startTimestampNs", ns(rng, atMs)),
    ...rng.maybe(0.9, "durationNs", ns(rng, rng.int(0, 600_000))),
    ...rng.maybe(0.3, "clientSwitchingBandMetadata", {
      ...rng.maybe(0.85, "clientId", rng.pick([0, 1, 2882343476])),
      ...rng.maybe(0.85, "fromBand", rng.pick(["RF_2GHZ", "RF_5GHZ", ""])),
      ...rng.maybe(0.85, "toBand", rng.pick(["RF_5GHZ", "RF_5GHZ_HIGH", ""])),
    }),
  };
}

const GPS_NOW = Date.UTC(2026, 6, 10) - 315_964_800_000;

function outageJson(rng: Rng): Record<string, unknown> {
  return {
    ...rng.maybe(0.93, "cause", cause(rng)),
    ...rng.maybe(0.93, "startTimestampNs", ns(rng, GPS_NOW + rng.int(0, DAY))),
    ...rng.maybe(0.9, "durationNs", ns(rng, rng.int(0, 600_000))),
    ...rng.maybe(0.4, "didSwitch", true),
  };
}

/** Bit widths and wraps of the ring buffer matter more than its length: 900 on
 *  hardware, short here so that every index is seen. */
export function historyJson(rng: Rng, counter?: number, length = rng.pick([1, 2, 7, 60, 60, 300])): Record<string, unknown> {
  const current = counter ?? rng.pick([1, length - 1, length, length + 1, rng.int(1, 5 * length), rng.int(1, 4e6)]);
  // One history in four has a reading here and there that is not a number.
  const holes = rng.chance(0.25);
  const series = (make: () => number) => Array.from({ length }, () => (holes && rng.chance(0.05) ? "NaN" : make()));
  return {
    current: rng.chance(0.9) ? String(current) : current,
    popPingLatencyMs: Array.from({ length }, () =>
      rng.chance(0.04) ? rng.pick([0, -1, "NaN", "Infinity"]) : latency(rng),
    ),
    ...rng.maybe(0.95, "popPingDropRate", series(() => (rng.chance(0.8) ? 0 : rng.chance(0.5) ? 1 : rng.f32(0, 1)))),
    ...rng.maybe(0.95, "downlinkThroughputBps", series(() => rng.f32(0, 3e8))),
    ...rng.maybe(0.95, "uplinkThroughputBps", series(() => rng.f32(0, 4e7))),
    ...rng.maybe(0.9, "powerIn", series(() => rng.f32(15, 110))),
    ...rng.maybe(0.3, "outages", rng.list(0, 4, () => outageJson(rng))),
    ...rng.maybe(0.3, "eventLog", rng.chance(0.9) ? { events: rng.list(0, 4, () => eventJson(rng, Date.UTC(2026, 6, 10))) } : {}),
  };
}

export function outageEvent(rng: Rng, atMs: number): Record<string, unknown> {
  return {
    startMs: atMs,
    durationMs: rng.pick([0, 1, -5, rng.int(0, 900_000)]),
    cause: cause(rng),
    severity: rng.pick(["advisory", "warning", "critical"]),
    ...rng.maybe(0.15, "bandSwitch", { clientId: rng.int(0, 5), fromBand: "RF_2GHZ", toBand: "RF_5GHZ" }),
  };
}

const NOW = 1_783_680_000_123;

export function telemetryCases(c: Collector, history: Record<string, unknown>): void {
  for (const op of ["telemetry.canonicalCause", "telemetry.outageEventKind", "telemetry.knownEventKind"]) {
    c.hand(op, ...[...CAUSES, ...AWKWARD_CAUSES].map((text) => [text]));
    c.random(op, 300, (rng) => [cause(rng)]);
  }

  // The dish's history as recorded, and its ring turned to every awkward counter.
  const ring = (history.popPingLatencyMs as unknown[]).length;
  const recorded = Number(history.current);
  for (const current of [recorded, 1, 2, ring - 1, ring, ring + 1, 2 * ring, 2 * ring + 1])
    c.add("fixture", "telemetry.decodeHistoryWindow", { ...history, current: String(current) }, NOW);
  c.hand(
    "telemetry.decodeHistoryWindow",
    [{}, NOW],
    [{ current: "0", popPingLatencyMs: [20] }, NOW],
    [{ popPingLatencyMs: [20] }, NOW],
    [{ current: "5", popPingLatencyMs: [] }, NOW],
    [{ current: "5" }, NOW],
    [{ current: 3, popPingLatencyMs: [10, 0, -3, 12] }, NOW],
    [{ current: "4", popPingLatencyMs: [10, 11, 12], popPingDropRate: [1], powerIn: [50, 51] }, NOW],
    [{ current: "2", popPingLatencyMs: ["NaN", "Infinity"] }, NOW],
    ...["popPingDropRate", "downlinkThroughputBps", "uplinkThroughputBps", "powerIn"].map((field) => [{ current: "3", popPingLatencyMs: [20, 21, 22], powerIn: [50, 51, 52], [field]: [1, "NaN"] }, NOW]),
    [{ current: "1", popPingLatencyMs: ["NaN"], popPingDropRate: ["NaN"], downlinkThroughputBps: ["NaN"], uplinkThroughputBps: ["NaN"], powerIn: ["NaN"] }, NOW],
  );
  c.random("telemetry.decodeHistoryWindow", 200, (rng) => [historyJson(rng), rng.int(1.6e12, 1.9e12)]);

  c.add("fixture", "telemetry.decodeOutageEvents", history);
  c.hand(
    "telemetry.decodeOutageEvents",
    [{}],
    [{ outages: [] }],
    [{ outages: [{}] }],
    [{ outages: [{ cause: "BOOTING", startTimestampNs: "1000000", durationNs: "999999" }] }],
    [{ outages: [{ cause: "BOOTING", startTimestampNs: "-315964783000000001", durationNs: "-1999999" }] }],
    [{ outages: [{ cause: "NO_PINGS", startTimestampNs: "1467715200999999999", durationNs: "15000000000" }] }],
    [{ outages: [{ cause: "NO_SATS" }], eventLog: { events: [] } }],
    [{ outages: [{ cause: "NO_SATS" }], eventLog: {} }],
    [{ outages: [{ cause: "NO_SATS" }], eventLog: { events: [{}] } }],
    [{ eventLog: { events: [{ startTimestampNs: "9223372036854775807", durationNs: "9223372036854775807" }] } }],
    [{ eventLog: { events: [{ startTimestampNs: "-1", durationNs: "1" }] } }],
    [{ eventLog: { events: [{ startTimestampNs: "soon" }] } }],
  );
  c.random("telemetry.decodeOutageEvents", 200, (rng) => [historyJson(rng, 5, 1)]);
  c.hand("telemetry.decodeWifiHistoryEvents", [{}], [{ eventLog: {} }], [{ eventLog: { events: [] } }]);
  c.random("telemetry.decodeWifiHistoryEvents", 200, (rng) => [
    { eventLog: { events: rng.list(0, 6, () => eventJson(rng, Date.UTC(2026, 6, 10) + rng.int(0, DAY))) } },
  ]);

  c.hand("telemetry.sameOutageEvents", [[], []]);
  c.random("telemetry.sameOutageEvents", 250, (rng) => {
    const events = rng.list(0, 4, () => outageEvent(rng, NOW + rng.int(0, 5)));
    if (rng.chance(0.3)) return [events, structuredClone(events)];
    const other = structuredClone(events);
    if (other.length === 0 || rng.chance(0.15)) return [events, [...other, outageEvent(rng, NOW)]];
    const changed = rng.pick(other);
    const field = rng.pick(["startMs", "durationMs", "cause", "severity", "bandSwitch", "fromBand", "toBand", "clientId"]);
    const band = { clientId: 1, fromBand: "RF_2GHZ", toBand: "RF_5GHZ", ...(changed.bandSwitch as object) };
    if (field === "startMs" || field === "durationMs") (changed[field] as number) += 1;
    else if (field === "cause") changed.cause = `${changed.cause as string} `;
    else if (field === "severity") changed.severity = changed.severity === "critical" ? "warning" : "critical";
    else if (field === "bandSwitch") changed.bandSwitch = changed.bandSwitch ? undefined : band;
    else changed.bandSwitch = { ...band, [field]: field === "clientId" ? 9 : "RF_6GHZ" };
    return [events, other];
  });

  const drops = (rates: number[]) => [rates.map((dropRate) => ({ dropRate }))];
  c.hand(
    "telemetry.isStarlinkOutage",
    drops([]),
    drops(Array(7).fill(1) as number[]),
    drops(Array(8).fill(1) as number[]),
    drops([0, ...(Array(8).fill(1) as number[])]),
    drops([1, 0, ...(Array(7).fill(1) as number[])]),
    drops([...(Array(8).fill(1) as number[]), 0]),
    drops([...(Array(7).fill(1) as number[]), 0.9999999]),
    drops([...(Array(7).fill(1) as number[]), 1.5]),
  );
  c.random("telemetry.isStarlinkOutage", 100, (rng) => drops(rng.list(5, 12, () => (rng.chance(0.93) ? 1 : 0.5))));

  c.hand("telemetry.readRouterLatencyMs", [undefined], [0], [-0.5], [1e-9], [18.07], [NaN], [Infinity], [-Infinity], ["NaN"]);
  c.random("telemetry.readRouterLatencyMs", 40, (rng) => [rng.f32(-5, 200)]);
  c.hand("telemetry.readRouterPingSuccessPercent", [undefined], [0], [1], [1.0000001], [-1e-9], [0.05], [NaN], [Infinity], ["NaN"]);
  c.random("telemetry.readRouterPingSuccessPercent", 60, (rng) => [rng.f32(-0.2, 1.2)]);

  c.random("telemetry.selectFreshSamples", 200, (rng) => {
    const samples = sampleRun(rng, NOW, rng.int(0, 12));
    const newestCounter = rng.int(0, 30);
    const last = samples.at(-1)?.timestampMs ?? NOW;
    const counter = rng.pick([0, newestCounter, newestCounter + 1, Math.max(0, newestCounter - rng.int(0, 15))]);
    const newestSampleMs = rng.pick([0, last, last - 500, last - 501, last - 499, last - rng.int(0, 15_000)]);
    return [{ samples, newestCounter }, { counter, newestSampleMs }];
  });

  c.random("telemetry.TelemetryAccumulator", 120, (rng) => {
    const calls: [string, unknown[]][] = [];
    const length = rng.pick([10, 30, 60]);
    let counter = rng.int(1, 200);
    let now = NOW;
    if (rng.chance(0.4)) calls.push(["seed", [sampleRun(rng, now - rng.int(0, 40) * SECOND, rng.int(0, 30))]]);
    for (let poll = rng.int(1, 6); poll > 0; poll--) {
      const router = rng.pick([
        undefined,
        {},
        { latencyMs: 0, pingSuccessPercent: 0 },
        { latencyMs: null, pingSuccessPercent: 99.5 },
        { latencyMs: rng.f32(10, 60), pingSuccessPercent: null },
        { latencyMs: rng.f32(10, 60), pingSuccessPercent: 100 },
      ]);
      const history = historyJson(rng, counter, length);
      const window = rng.chance(0.15) ? c.oracle.call("telemetry.decodeHistoryWindow", history, now) : undefined;
      calls.push(["ingest", [history, now, router, window]]);
      if (rng.chance(0.1)) calls.push(["seed", [sampleRun(rng, now, 3)]]);
      const elapsed = rng.pick([0, 1, 1, 2, 5, length + 3]);
      now += elapsed * SECOND + rng.int(-300, 300);
      // A reboot sends the counter back to the start; the clock carries on.
      counter = rng.chance(0.12) ? rng.int(1, 9) : counter + elapsed;
    }
    return [{ new: [rng.pick([5_000, 30_000, 3_600_000, 21_600_000])], calls }];
  });
}

export function energyFoldCases(c: Collector, history: Record<string, unknown>): void {
  const recorded = (c.oracle.call("telemetry.decodeHistoryWindow", history, NOW) as { samples: Sample[] }).samples;
  for (const op of ["energyBuckets.foldSamplesToMinutes", "latencyBuckets.foldSamplesToLatencyMinutes"]) {
    c.add("fixture", op, recorded);
    c.hand(op, [[]]);
    c.random(op, 150, (rng) => {
      const samples = sampleRun(rng, NOW + rng.int(0, DAY), rng.int(1, 150));
      if (rng.chance(0.2)) samples.push(...sampleRun(rng, NOW - MINUTE, 5)); // out of order
      return [samples];
    });
  }
  c.hand(
    "energyBuckets.foldSamplesToMinutes",
    [[{ ...sample0, timestampMs: 59_999 }, { ...sample0, timestampMs: 60_000 }]],
    [[{ ...sample0, timestampMs: -1 }]],
    // Rows from before these were recorded.
    [[{ timestampMs: NOW, latencyMs: null, dropRate: 0 }]],
    [[{ ...sample0, powerW: null, downlinkBps: null, uplinkBps: null }]],
  );
  c.hand(
    "latencyBuckets.foldSamplesToLatencyMinutes",
    [[{ ...sample0, latencyMs: 0, routerLatencyMs: -4 }]],
    [[{ ...sample0, latencyMs: 0.5, routerLatencyMs: 0.25 }, { ...sample0, latencyMs: 1, routerLatencyMs: 3 }]],
    [[{ ...sample0, latencyMs: Infinity, routerLatencyMs: NaN, dropRate: NaN }]],
    [[{ ...sample0, latencyMs: 10, routerLatencyMs: 9.999999 }, { ...sample0, latencyMs: 1000, routerLatencyMs: 999.99 }]],
  );
}

const sample0: Sample = {
  timestampMs: NOW,
  latencyMs: 25,
  dropRate: 0,
  downlinkBps: 1e6,
  uplinkBps: 1e5,
  powerW: 50,
  routerLatencyMs: null,
  routerPingSuccessPercent: null,
};

export { minuteBucket, sample };
