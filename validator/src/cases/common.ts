// What every case file shares: how cases are collected, and the moments in time
// and device-shaped values they are built from.

import { encode, type Wire } from "../codec.ts";
import type { Oracle } from "../oracle.ts";
import { Rng } from "../rng.ts";

export type Source = "hand" | "fixture" | "mined" | "random";

export interface Case {
  op: string;
  args: Wire[];
  source: Source;
  /** For live ops: how the fake device behaves. */
  scenario?: string;
}

export class Collector {
  readonly cases: Case[] = [];

  constructor(
    readonly oracle: Oracle,
    private readonly options: { seed: string; scale: number; wants: (op: string) => boolean },
  ) {}

  /** One case; arguments are written in the original's own values. */
  add(source: Source, op: string, ...args: unknown[]): void {
    if (this.options.wants(op)) this.cases.push({ op, args: args.map(encode), source });
  }

  hand(op: string, ...argLists: unknown[][]): void {
    for (const args of argLists) this.add("hand", op, ...args);
  }

  /** `count` random cases, drawn from this op's own stream. */
  random(op: string, count: number, make: (rng: Rng, index: number) => unknown[]): void {
    if (!this.options.wants(op)) return;
    const rng = new Rng(`${this.options.seed}/${op}`);
    const total = Math.max(1, Math.round(count * this.options.scale));
    for (let index = 0; index < total; index++) this.add("random", op, ...make(rng, index));
  }

  sequence(
    source: Source,
    op: string,
    construct: unknown[],
    calls: [method: string, args: unknown[]][],
  ): void {
    this.add(source, op, { new: construct, calls });
  }
}

export const SECOND = 1_000;
export const MINUTE = 60 * SECOND;
export const HOUR = 60 * MINUTE;
export const DAY = 24 * HOUR;

/** Every moment from 2018 to 2027 at which this process's zone moves its clocks. */
export function clockChanges(): number[] {
  const found: number[] = [];
  const offset = (ms: number) => new Date(ms).getTimezoneOffset();
  const end = Date.UTC(2028, 0, 1);
  for (let day = Date.UTC(2018, 0, 1); day < end; day += DAY) {
    if (offset(day) === offset(day + DAY)) continue;
    let [low, high] = [day, day + DAY];
    while (high - low > 1) {
      const middle = Math.floor((low + high) / 2);
      if (offset(middle) === offset(low)) low = middle;
      else high = middle;
    }
    found.push(high);
  }
  return found;
}

/** Moments worth asking a local-time function about: around clock changes, month
 *  and year ends, leap days and local midnights. */
export function awkwardMoments(): number[] {
  const at = (...parts: [number, number, number, number?, number?, number?, number?]) =>
    new Date(...parts).getTime();
  const moments = [
    at(2024, 1, 29, 12), // leap day
    at(2024, 1, 29),
    at(2025, 1, 28, 23, 59, 59, 999),
    at(2025, 2, 1),
    at(2024, 11, 31, 23, 59, 59, 999),
    at(2025, 0, 1),
    at(2025, 0, 1, 0, 0, 0, 1),
    at(2026, 0, 31, 12),
    at(2026, 2, 31, 18, 30),
    at(2026, 4, 31, 6),
    at(2026, 6, 10, 12),
    at(2026, 6, 12, 23, 59), // a Sunday
    at(2026, 6, 13), // a Monday
    at(2026, 9, 31, 0, 30),
    Date.UTC(2026, 6, 1), // the UTC month end, elsewhere mid-evening
    Date.UTC(2026, 11, 31, 23, 30),
  ];
  for (const change of clockChanges())
    for (const offset of [-DAY, -HOUR, -1, 0, 1, 30 * MINUTE, HOUR, 12 * HOUR, 23 * HOUR, DAY])
      moments.push(change + offset);
  return moments;
}

const changesNow = clockChanges();

/** A random moment, one in three of them close to a clock change where there is one. */
export function moment(rng: Rng): number {
  if (changesNow.length > 0 && rng.chance(0.33))
    return rng.pick(changesNow) + rng.int(-30 * HOUR, 30 * HOUR);
  if (rng.chance(0.15)) {
    const midnight = new Date(rng.int(2019, 2027), rng.int(0, 11), rng.pick([1, 1, 15, 28, 31]));
    return midnight.getTime() + rng.pick([-1, 0, 0, 1, MINUTE]);
  }
  return rng.int(Date.UTC(2019, 0, 1), Date.UTC(2027, 11, 31));
}

export interface Sample {
  timestampMs: number;
  latencyMs: number | null;
  dropRate: number;
  downlinkBps: number;
  uplinkBps: number;
  powerW: number;
  routerLatencyMs: number | null;
  routerPingSuccessPercent: number | null;
}

export function latency(rng: Rng): number {
  if (rng.chance(0.1)) return rng.pick([0.4, 0.9, 1, 4.5, 10, 20, 99.99999, 100, 150, 200, 300, 500, 1000, 1000.5]);
  return rng.chance(0.85) ? rng.f32(15, 90) : rng.f32(90, 1500);
}

export function sample(rng: Rng, timestampMs: number): Sample {
  const down = rng.chance(0.1);
  return {
    timestampMs,
    latencyMs: down || rng.chance(0.05) ? null : latency(rng),
    dropRate: down ? 1 : rng.chance(0.8) ? 0 : rng.f32(0, 1),
    downlinkBps: down ? 0 : rng.f32(0, 3e8),
    uplinkBps: down ? 0 : rng.f32(0, 4e7),
    powerW: rng.f32(15, 110),
    routerLatencyMs: rng.chance(0.6) ? latency(rng) : null,
    routerPingSuccessPercent: rng.chance(0.6) ? rng.pick([100, 0, 95.5, 99.90000152587891]) : null,
  };
}

/** Consecutive seconds of samples, with the odd gap. */
export function sampleRun(rng: Rng, endMs: number, count: number): Sample[] {
  const samples: Sample[] = [];
  let at = endMs;
  for (let index = 0; index < count; index++) {
    samples.push(sample(rng, at));
    at -= rng.chance(0.02) ? rng.int(2, 400) * SECOND : SECOND;
  }
  return samples.reverse();
}

export interface MinuteBucket {
  minute: number;
  wattSeconds: number;
  samples: number;
  downlinkBits?: number;
  uplinkBits?: number;
}

export function minuteBucket(rng: Rng, atMs: number): MinuteBucket {
  return {
    minute: Math.floor(atMs / MINUTE) * 60,
    wattSeconds: rng.float(0, 6_000),
    samples: rng.int(1, 60),
    // Rows written before traffic was recorded have neither.
    ...(rng.chance(0.85)
      ? { downlinkBits: rng.float(0, 1e10), uplinkBits: rng.float(0, 1e9) }
      : {}),
  };
}

export const DEVICE_KEYS = ["111", "222", "333", "aa:bb:cc:XX:XX:XX", "4294967295"];
