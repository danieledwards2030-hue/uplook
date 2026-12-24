import { Rng } from "../rng.ts";
import { Collector, DAY, HOUR, MINUTE, minuteBucket, sampleRun, SECOND } from "./common.ts";
import { cause, outageEvent } from "./telemetry.ts";

type Json = Record<string, unknown>;
const NOW = 1_783_680_000_000;

const THERMAL = ["thermalThrottle", "thermalShutdown", "powerSupplyThermalThrottle"];

function episode(rng: Rng, near: number): Json {
  const startMs = near + rng.pick([-20 * MINUTE, -5 * MINUTE, -5 * MINUTE - 1, 0, 1, rng.int(-HOUR, 10 * MINUTE)]);
  return {
    alertKey: rng.pick([...THERMAL, "isHeating", "isHeating", "motorsStuck"]),
    startMs,
    endMs: rng.chance(0.3) ? null : startMs + rng.int(0, 20 * MINUTE),
  };
}

function report(rng: Rng, index: number, near: number): Json {
  const startMs = near + rng.int(-3 * DAY, 3 * DAY);
  const endMs = startMs + rng.pick([0, 30 * SECOND, rng.int(0, 15 * MINUTE), rng.int(0, 2 * DAY)]);
  const source = rng.pick(["starlinkOutage", "starlinkOutage", "dishUnreachable"]);
  return {
    id: `system:${source}:${startMs}:${index}`,
    source,
    startMs,
    endMs,
    durationMs: endMs - startMs,
    cause: rng.chance(0.3) ? null : rng.pick(["NO_PINGS", "BOOTING", "SLEEPING", "STOWED", "OBSTRUCTED"]),
    beforeDrop: {
      windowStartMs: startMs - 5 * MINUTE, windowEndMs: startMs, coverageSeconds: 0, latencyAvgMs: null,
      downlinkAvgBps: null, uplinkAvgBps: null, dropRateAvg: null, heaterActive: false, source: "minute-buckets",
    },
    thermal: [],
    generatedAtMs: endMs,
    ...(source === "dishUnreachable" ? rng.maybe(0.6, "watchedMs", rng.int(0, endMs - startMs)) : {}),
  };
}

export function outageCases(c: Collector): void {
  c.hand("postmortem.isOutageSourceKey", ["starlinkOutage"], ["dishUnreachable"], ["routerUnreachable"], [""]);
  c.hand("postmortem.initialReportHistorySinceMs", [NOW, true], [NOW, false]);
  c.hand("postmortem.reportWindowMs", ...[null, "", "0", "-1", "1", "0.5", "371", "372", "1e2", " 7 ", "abc", "NaN", "Infinity", "30"].map((days) => [days]));
  c.random("postmortem.foldDishCheck", 100, (rng) => [
    rng.chance(0.25) ? null : { lastFailedMs: NOW - rng.pick([-5, 0, 4_000, 15_000, 15_001, HOUR]), watchedMs: rng.int(0, HOUR) },
    rng.chance(0.4),
    NOW,
    15_000,
  ]);

  const outageRun = (rng: Rng, end: number) => {
    const samples = sampleRun(rng, end, rng.pick([0, 20, 59, 60, 61, 100, 330]));
    // The dropped seconds leading up to the moment the recorder noticed.
    for (const sample of samples.slice(-rng.int(0, 14))) Object.assign(sample, { dropRate: rng.chance(0.97) ? 1 : 0.4, latencyMs: null });
    return samples;
  };
  c.random("postmortem.outageStartMs", 120, (rng) => [rng.pick(["starlinkOutage", "starlinkOutage", "dishUnreachable"]), NOW, outageRun(rng, NOW + rng.int(-2, 5) * SECOND)]);
  c.random("postmortem.buildOutageReport", 250, (rng) => {
    const startMs = NOW + rng.int(0, 59) * SECOND;
    const endMs = startMs + rng.int(0, 10 * MINUTE);
    return [
      {
        source: rng.pick(["starlinkOutage", "dishUnreachable"]),
        startMs,
        endMs,
        dishEvents: rng.list(0, 5, () => outageEvent(rng, rng.pick([startMs - 30_000, startMs + 30_000, endMs + 30_000, endMs + 30_001, startMs + rng.int(-2 * MINUTE, 2 * MINUTE)]))),
        samples: outageRun(rng, startMs + rng.int(-3, 3) * SECOND),
        minuteBuckets: rng.list(0, 9, () => minuteBucket(rng, startMs - rng.int(-1, 8) * MINUTE)),
        dishAlerts: rng.list(0, 4, () => episode(rng, startMs)),
        generatedAtMs: endMs + SECOND,
        ...rng.maybe(0.6, "watchedMs", rng.pick([null, 0, 5_000, HOUR])),
      },
    ];
  });
  // One more second of history, enough only if it counts, sitting on the edges of the five minutes before the drop.
  for (const before of [299 * SECOND, 300 * SECOND - 1, 300 * SECOND, 300 * SECOND + 1, 0, 1]) {
    const rng = new Rng(`edge ${before}`);
    const held = [...sampleRun(rng, NOW, 59).map((sample, index) => ({ ...sample, timestampMs: NOW - (index + 1) * SECOND })), { ...sampleRun(rng, NOW - before, 1)[0] }].sort((a, b) => a.timestampMs - b.timestampMs);
    const input = { source: "dishUnreachable", startMs: NOW, endMs: NOW + MINUTE, dishEvents: [outageEvent(rng, NOW)], dishAlerts: [], generatedAtMs: NOW + MINUTE };
    c.hand(
      "postmortem.buildOutageReport",
      [{ ...input, samples: held, minuteBuckets: [] }],
      [{ ...input, samples: held.slice(0, 1), minuteBuckets: [{ ...minuteBucket(rng, NOW - Math.max(before, MINUTE)), samples: 1 }] }],
      // The only reading of latency in the window.
      [{ ...input, samples: held.map((sample, index) => ({ ...sample, dropRate: 0, latencyMs: index === 30 ? 41.5 : null })), minuteBuckets: [] }],
    );
  }
  c.random("postmortem.assignReports", 150, (rng) => {
    const reports = rng.list(0, 5, (index) => {
      const made = report(rng, index, NOW);
      const startMs = NOW + rng.int(0, 10) * MINUTE;
      return { ...made, startMs, endMs: startMs + rng.int(0, 3 * MINUTE) };
    });
    return [reports, rng.list(0, 6, () => outageEvent(rng, NOW + rng.int(0, 20) * 30_000))];
  });

  c.random("uptimeSummary.isOutage", 60, (rng) => [{ ...report(rng, 0, NOW), cause: rng.chance(0.2) ? null : cause(rng) }]);
  // A day is graded by how long the outages in it lasted, so sit on each limit.
  const day = { t: NOW / 1000 - ((NOW / 1000) % 86_400), sampledSeconds: 80_000, expectedSeconds: 86_400 };
  for (const lasted of [0, 1, 59_999, 60_000, 60_001, 599_999, 600_000, 600_001])
    for (const source of ["starlinkOutage", "dishUnreachable"]) {
      const startMs = day.t * 1000 + HOUR;
      const made = { ...report(new Rng("graded"), 0, NOW), source, cause: null, startMs, endMs: startMs + lasted, durationMs: lasted, watchedMs: lasted };
      c.add("hand", "uptimeSummary.buildUptimeSummary", [made], [day], 0);
      c.add("hand", "uptimeSummary.buildUptimeSummary", [made], [{ ...day, sampledSeconds: 0 }], 0);
    }
  c.random("uptimeSummary.buildUptimeSummary", 200, (rng) => {
    const first = Math.floor(NOW / DAY) * 86_400 - 40 * 86_400;
    const days = rng.int(0, 45);
    const coverage = Array.from({ length: days }, (_, index) => ({
      t: first + index * 86_400,
      sampledSeconds: rng.pick([0, 86_400, rng.int(0, 86_400)]),
      expectedSeconds: rng.pick([86_400, 86_400, 82_800, 90_000, 0]),
    }));
    const start = first * 1000;
    const reports = rng.list(0, 12, (index) => report(rng, index, start + rng.int(0, 45) * DAY));
    return [reports, rng.chance(0.2) ? rng.shuffle(coverage) : coverage, start + rng.pick([-DAY, 0, 20 * DAY, 20 * DAY + HOUR, 60 * DAY])];
  });
  c.hand("uptimeSummary.dayNoonMs", [{ startMs: NOW }]);
  c.random("uptimeSummary.reportsOnDay", 80, (rng) => [rng.list(0, 8, (index) => report(rng, index, NOW)), { startMs: NOW, endMs: NOW + DAY }]);
  alertCases(c);
}

function alertCases(c: Collector): void {
  const { DISH_ALERTS, ROUTER_ALERTS, SYSTEM_ALERTS } = c.oracle.modules.alertDefinitions as {
    DISH_ALERTS: Json[];
    ROUTER_ALERTS: Json[];
    SYSTEM_ALERTS: Record<string, Json>;
  };
  const dishKeys = DISH_ALERTS.map((spec) => spec.key as string);
  const routerKeys = ROUTER_ALERTS.map((spec) => spec.key as string);
  const systemKeys = Object.keys(SYSTEM_ALERTS);

  c.hand("alertDefinitions.firingSystemAlert", ...Object.values(SYSTEM_ALERTS).map((spec) => [spec]));
  c.hand("alertDefinitions.resolveAlerts", [DISH_ALERTS, undefined, "dish"], [ROUTER_ALERTS, {}, "router"], [[], { a: true }, "dish"]);
  const flags = (rng: Rng, keys: string[], likely = 0.15): Json =>
    Object.fromEntries(rng.some([...keys, "somethingNew"], 0.4).map((key) => [key, rng.chance(likely * 2)]));
  c.random("alertDefinitions.resolveAlerts", 60, (rng) =>
    rng.chance(0.5) ? [DISH_ALERTS, flags(rng, dishKeys), "dish"] : [ROUTER_ALERTS, flags(rng, routerKeys), "router"],
  );
  c.random("alertDefinitions.sortBySeverity", 60, (rng) => [
    rng.shuffle([...DISH_ALERTS, ...ROUTER_ALERTS]).slice(0, rng.int(0, 12)).map((spec) => ({ ...spec, source: "dish", active: true })),
  ]);

  // Each flag on its own, on and off again: this pins every definition's wording,
  // severity and notify rule.
  for (const [source, keys] of [["dish", dishKeys], ["router", routerKeys], ["system", systemKeys]] as const)
    for (const key of keys)
      c.sequence("hand", "alertEngine.AlertEngine", [], [
        ["update", [{ [source]: { alerts: { [key]: true }, atMs: NOW } }]],
        ["activeAlerts", []],
        ["update", [{ [source]: { alerts: { [key]: false }, atMs: NOW + SECOND } }]],
        ["statusList", []],
      ]);
  c.random("alertEngine.AlertEngine", 250, (rng) => {
    const restored = rng.chance(0.4)
      ? rng.list(1, 5, () => rng.pick([
          { source: "dish", key: rng.pick(dishKeys) }, { source: "router", key: rng.pick(routerKeys) },
          { source: "system", key: rng.pick(systemKeys) }, { source: "dish", key: "retired" },
        ]))
      : undefined;
    const calls: [string, unknown[]][] = [];
    for (let step = rng.int(1, 10); step > 0; step--) {
      const atMs = NOW - step * SECOND;
      calls.push([
        "update",
        [
          {
            ...rng.maybe(0.6, "dish", {
              alerts: rng.chance(0.25) ? null : { ...flags(rng, dishKeys), ...rng.maybe(0.4, "noEthernetLink", true) },
              atMs,
              ...rng.maybe(0.5, "ethSpeedMbps", rng.pick([0, 100, 1000])),
              ...rng.maybe(0.5, "routerPresence", rng.pick(["present", "bypassed", "absent"])),
            }),
            ...rng.maybe(0.6, "router", { alerts: rng.chance(0.3) ? null : flags(rng, routerKeys), atMs }),
            ...rng.maybe(0.4, "system", { alerts: flags(rng, systemKeys, 0.3), atMs }),
          },
        ],
      ]);
      if (rng.chance(0.4)) calls.push(["activeAlerts", []]);
      if (rng.chance(0.2)) calls.push(["statusList", []]);
    }
    calls.push(["activeAlerts", []]);
    return [{ new: restored ? [restored] : [], calls }];
  });

  const states = [true, false, null].flatMap((wanted) => [true, false].flatMap((deliverable) => [{ wanted, deliverable }, { wanted, deliverable, reason: "blocked" }]));
  c.hand("alertNotification.notificationsRequested", ...states.map((state) => [state]));
  c.hand("alertNotification.notificationsProblem", ...states.map((state) => [state]));
  c.random("alertNotification.NotificationThrottle", 80, (rng) => {
    let now = NOW;
    const calls = rng.list(1, 12, (): [string, unknown[]] => {
      now += rng.pick([0, 1, 30_000, 59_999, 60_000]);
      return ["allow", [rng.pick(["a", "b"]), now]];
    });
    return [{ new: rng.pick<unknown[]>([[], [60_000], [0], [1_000]]), calls }];
  });
}
