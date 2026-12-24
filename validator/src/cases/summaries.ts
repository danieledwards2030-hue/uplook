import type { Rng } from "../rng.ts";
import {
  awkwardMoments,
  Collector,
  DAY,
  HOUR,
  MINUTE,
  minuteBucket,
  moment,
  sampleRun,
  SECOND,
} from "./common.ts";

const RANGES = ["1h", "6h", "12h", "today", "day", "365d", "week", "month"];
// `startSec` is a function and cannot cross; these exports never read it.
const SPECS = [
  { group: "fixed", fixedSec: 300 },
  { group: "fixed", fixedSec: 1_800 },
  { group: "fixed", fixedSec: 3_600 },
  { group: "calendarDay" },
  { group: "calendarWeek" },
  { group: "calendarMonth" },
];
const SPAN: Record<string, number> = {
  "1h": HOUR,
  "6h": 6 * HOUR,
  "12h": 12 * HOUR,
  today: DAY,
  day: 14 * DAY,
  "365d": 370 * DAY,
  week: 84 * DAY,
  month: 366 * DAY,
};

const sec = (ms: number): number => Math.floor(ms / 1000);

type Source = Record<string, unknown>;

/** A latency bucket for one minute, folded by the original from made-up samples. */
export function latencyMinute(c: Collector, rng: Rng, atMs: number): Source {
  const start = Math.floor(atMs / MINUTE) * MINUTE;
  const samples = sampleRun(rng, start + 59 * SECOND, rng.int(1, 12)).filter(
    (sample) => sample.timestampMs >= start,
  );
  if (rng.chance(0.2)) for (const sample of samples) sample.latencyMs = null;
  const folded = c.oracle.call("latencyBuckets.foldSamplesToLatencyMinutes", samples) as Map<number, Source>;
  return [...folded.values()][0];
}

const latencyMonth = (c: Collector, rng: Rng): Source => {
  const { minute, ...rest } = latencyMinute(c, rng, moment(rng));
  return { month: minute, ...rest };
};

/** Bucket times spread over a range, plus some just outside it. */
const spread = (rng: Rng, now: number, range: string, count: number): number[] =>
  rng.list(0, count, () =>
    rng.chance(0.4) ? now - rng.int(0, 2 * HOUR) : now - Math.floor(rng.float(-0.02, 1.1) * SPAN[range]),
  );

export function summaryCases(c: Collector): void {
  const moments = awkwardMoments();
  const dates = moments.map((ms) => [new Date(ms)]);
  for (const op of [
    "energyBuckets.startOfYearSec",
    "energyBuckets.uptimeCalendarStartSec",
    "energyBuckets.minuteRetentionStartSec",
    "latencyBuckets.latencyYearStartSec",
  ]) {
    c.hand(op, ...dates);
    c.random(op, 80, (rng) => [new Date(moment(rng))]);
  }
  for (const op of ["energyBuckets.monthKeyOf", "latencyBuckets.latencyMonthKeyOf"]) {
    c.hand(op, ...moments.map((ms) => [sec(ms)]));
    c.random(op, 80, (rng) => [sec(moment(rng))]);
  }

  for (const spec of SPECS) {
    c.hand("energySummary.groupKeyOf", ...moments.map((ms) => [sec(ms), spec]));
    c.hand(
      "energySummary.nextGroupKey",
      ...moments.map((ms) => [c.oracle.call("energySummary.groupKeyOf", sec(ms), spec), spec]),
    );
  }
  c.random("energySummary.groupKeyOf", 150, (rng) => [sec(moment(rng)), rng.pick(SPECS)]);
  c.random("energySummary.nextGroupKey", 150, (rng) => [sec(moment(rng)), rng.pick(SPECS)]);
  c.random("energySummary.groupKeysInRange", 150, (rng) => {
    const spec = rng.pick(SPECS);
    const start = sec(moment(rng));
    const span = spec.fixedSec ? rng.int(-10, 40) * spec.fixedSec + rng.int(0, 400) : rng.int(-2, 60) * 86_400;
    return [start, start + span, spec];
  });

  for (const range of RANGES) {
    c.hand("energySummary.energyRangeBounds", ...moments.map((ms) => [range, new Date(ms)]));
    c.add("hand", "energySummary.summarizeEnergy", [], range, new Date(moments[8]));
    c.add("hand", "latencySummary.summarizeLatency", [], range, new Date(moments[8]));
  }
  c.random("energySummary.energyRangeBounds", 80, (rng) => [rng.pick(RANGES), new Date(moment(rng))]);
  c.random("energySummary.summarizeEnergy", 120, (rng) => {
    const range = rng.pick(RANGES);
    const now = moment(rng);
    return [spread(rng, now, range, 60).map((at) => minuteBucket(rng, at)), range, new Date(now)];
  });
  c.random("latencySummary.summarizeLatency", 120, (rng) => {
    const range = rng.pick(RANGES);
    const now = moment(rng);
    return [spread(rng, now, range, 40).map((at) => latencyMinute(c, rng, at)), range, new Date(now)];
  });

  c.random("energyBuckets.foldMinutesToMonths", 80, (rng) => {
    const now = moment(rng);
    return [rng.list(0, 40, () => minuteBucket(rng, now - rng.int(0, 100 * DAY)))];
  });
  c.random("latencyBuckets.foldLatencyMinutesToMonths", 60, (rng) => {
    const now = moment(rng);
    return [rng.list(0, 20, () => latencyMinute(c, rng, now - rng.int(0, 100 * DAY)))];
  });
  c.random("latencyBuckets.replaceLatencyMinuteBucket", 20, (rng) => [
    rng.chance(0.5) ? latencyMinute(c, rng, moment(rng)) : undefined,
    latencyMinute(c, rng, moment(rng)),
  ]);
  c.random("latencyBuckets.addLatencyMonthBucket", 80, (rng) => [
    rng.chance(0.8) ? latencyMonth(c, rng) : undefined,
    latencyMonth(c, rng),
  ]);

  const edges = [0, 10, 20, 50, 90, 100, 150, 200, 300, 500, 1000];
  c.hand(
    "latencyBuckets.binIndexFor",
    ...edges.flatMap((edge) => [[edge], [edge - 1e-6], [edge + 1e-6]]),
    [-5],
    [1e9],
    [Infinity],
    [NaN],
  );
  c.random("latencyBuckets.binIndexFor", 60, (rng) => [rng.f32(0, 1200)]);

  const bins = (entries: Record<number, number>) => Array.from({ length: 16 }, (_, i) => entries[i] ?? 0);
  for (const p of [0, 0.5, 0.95, 0.99, 1])
    c.hand("latencySummary.percentile", [bins({}), p], [bins({ 3: 1 }), p], [bins({ 15: 4 }), p], [bins({ 0: 1, 14: 1 }), p], [bins({ 2: 50, 9: 50 }), p], [bins({ 2: 95, 11: 5 }), p]);
  c.hand("latencySummary.percentile", [bins({ 1: 2 }), 1.5], [bins({ 1: 2 }), -0.5]);
  c.random("latencySummary.percentile", 120, (rng) => [
    Array.from({ length: 16 }, () => (rng.chance(0.5) ? 0 : rng.int(1, 400))),
    rng.pick([0.5, 0.95, 0.99, rng.next()]),
  ]);

  const metrics = (over: object) => [{ count: 9, mean: 30, p50: 28, p95: 40, p99: 60, jitter: 8, spread: 32, dropPct: 0.2, ...over }];
  c.hand(
    "latencySummary.qualityScore",
    metrics({}),
    metrics({ count: 0 }),
    metrics({ p95: null }),
    metrics({ p99: null }),
    metrics({ jitter: null }),
    metrics({ dropPct: null }),
    metrics({ p95: 20, p99: 50, jitter: 5, dropPct: 0 }),
    metrics({ p95: 250, p99: 400, jitter: 60, dropPct: 5 }),
    metrics({ p95: 1000, p99: 1000, jitter: 400, dropPct: 100 }),
    metrics({ p95: 20, p99: 50, jitter: 5, dropPct: 0.25 }), // 99.5, a tie to round
    metrics({ p95: 20, p99: 50, jitter: 5, dropPct: 0.75 }),
  );
  c.random("latencySummary.qualityScore", 150, (rng) =>
    metrics({
      p95: rng.chance(0.05) ? null : rng.float(5, 300),
      p99: rng.chance(0.05) ? null : rng.float(20, 500),
      jitter: rng.chance(0.05) ? null : rng.float(0, 80),
      dropPct: rng.chance(0.1) ? null : rng.float(0, 7),
    }),
  );
  c.hand("latencySummary.gradeFor", ...[100, 90, 89, 89.99, 75, 74, 60, 59, 40, 39, 0, -1].map((score) => [score]));
  c.hand("latencySummary.gradeColorVar", ...["A", "B", "C", "D", "F", "", "a"].map((grade) => [grade]));
}
