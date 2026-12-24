import type { Rng } from "../rng.ts";
import { awkwardMoments, Collector, DAY, DEVICE_KEYS, HOUR, MINUTE, moment } from "./common.ts";

type Json = Record<string, unknown>;

const localDate = (ms: number): string => {
  const at = new Date(ms);
  const two = (value: number) => String(value).padStart(2, "0");
  return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}`;
};

export function scheduleWindow(rng: Rng, near: number): Json {
  const dated = rng.chance(0.3);
  const weekdays = dated && rng.chance(0.5) ? [] : rng.shuffle(rng.some([0, 1, 2, 3, 4, 5, 6], 0.6));
  return {
    weekdays,
    startMinute: rng.pick([0, 60, 90, 120, 150, 960, 1320, 1439, 1440, rng.int(0, 1440)]),
    endMinute: rng.pick([0, 60, 120, 150, 180, 420, 1200, 1440, rng.int(0, 1440)]),
    ...(dated ? rng.maybe(0.8, "fromDate", localDate(near + rng.int(-3, 3) * DAY)) : {}),
    ...(dated ? rng.maybe(0.8, "toDate", localDate(near + rng.int(-2, 5) * DAY)) : {}),
  };
}

export const schedule = (rng: Rng, near: number, fewest = 0): Json => ({
  mode: rng.pick(["allow", "block"]),
  windows: rng.list(fewest, 3, () => scheduleWindow(rng, near)),
});

export const cycle = (rng: Rng, now: number): Json =>
  rng.pick<() => Json>([
    () => ({ kind: "daily" }),
    () => ({ kind: "weekly", weekday: rng.int(0, 6) }),
    () => ({ kind: "monthly", day: rng.pick([1, 15, 28, 29, 30, 31]) }),
    () => ({ kind: "custom", days: rng.pick([1, 7, 30, 2.5, 0.2]), startMs: now - rng.int(-40, 400) * DAY + rng.int(0, HOUR) }),
    () => ({ kind: "billing", day: rng.pick([1, 5, 31]) }),
    () => ({ kind: "once" }),
  ])();

export function rule(rng: Rng, now: number): Json {
  const allocation = rng.pick([0, 1e9, 5e9, 1.25e12]);
  const anchorRx = rng.int(0, 1e10);
  const anchorTx = rng.int(0, 1e9);
  // Usage near the allowance, on it, and well to either side.
  const used = rng.pick([0, allocation - 1, allocation, allocation + 1, rng.int(0, 2e9), -5]);
  const timed = rng.chance(0.35);
  const grouped = rng.chance(0.45);
  const timetabled = rng.chance(0.35);
  const periodStartMs = now - rng.int(0, 5 * DAY);
  return {
    clientKey: rng.pick(DEVICE_KEYS),
    allocationBytes: allocation,
    autoPause: rng.chance(0.7),
    cycle: cycle(rng, now),
    anchorRx,
    anchorTx,
    observedRx: anchorRx + used,
    observedTx: anchorTx + rng.pick([0, 0, 1, -7, 1e6]),
    periodStartMs,
    periodEndMs: rng.pick([now + DAY, now + 1, now, now - 1, now - DAY, Infinity]),
    actedThisCycle: rng.chance(0.3),
    ...rng.maybe(0.3, "reachedAtMs", now - rng.pick([0, 59_999, 60_000, 60_001, 5 * MINUTE])),
    ...rng.maybe(0.8, "updatedMs", now - rng.int(0, DAY)),
    createdMs: now - 10 * DAY,
    ...(grouped ? { groupId: rng.pick(["group-a", "group-b"]) } : {}),
    ...(grouped ? rng.maybe(0.6, "sharedAllowance", rng.chance(0.9)) : {}),
    ...(timed
      ? {
          countdownMs: rng.pick([1, HOUR, 24 * HOUR]),
          ...rng.maybe(0.8, "countdownStartMs", now - rng.pick([0, HOUR - 1, HOUR, HOUR + 1, 25 * HOUR])),
          ...rng.maybe(0.7, "countdownActed", rng.chance(0.4)),
        }
      : {}),
    ...(timetabled
      ? {
          schedule: schedule(rng, now),
          ...rng.maybe(0.85, "windowEndMs", now + rng.pick([-1, 0, 1, HOUR, -HOUR])),
          ...rng.maybe(0.85, "windowBlocked", rng.chance(0.5)),
          ...rng.maybe(0.85, "windowActed", rng.chance(0.5)),
        }
      : {}),
  };
}

export const reading = (rng: Rng, clientKey: string): Json => ({
  clientKey,
  lifetimeRx: rng.int(0, 2e10),
  lifetimeTx: rng.int(0, 2e9),
});

const terms = (rng: Rng, now: number): Json => ({
  clientKey: rng.pick(DEVICE_KEYS),
  allocationBytes: rng.pick([0, 1e9, 5e9]),
  ...rng.maybe(0.7, "autoPause", rng.chance(0.5)),
  cycle: cycle(rng, now),
  lifetimeRx: rng.int(0, 2e10),
  lifetimeTx: rng.int(0, 2e9),
  nowMs: now,
  ...rng.maybe(0.4, "groupId", rng.pick(["group-a", "group-b"])),
  ...rng.maybe(0.4, "sharedAllowance", rng.chance(0.7)),
  ...rng.maybe(0.4, "countdownMs", rng.pick([0, -5, 0.4, 1.5, 2.5, HOUR, 24 * HOUR, 25 * HOUR])),
  ...rng.maybe(0.4, "schedule", schedule(rng, now)),
});

const usageMap = (rng: Rng): Map<string, number> =>
  new Map(rng.some(["group-a", "group-b"], 0.6).map((id) => [id, rng.pick([0, 1e9, 5e9, 999_999_999])]));

const NOW = 1_783_680_000_000;

export function meterCases(c: Collector): void {
  c.hand("dataMeter.listChanged", [[], []], [["a"], []], [["a", "b"], ["a", "b"]], [["a", "b"], ["b", "a"]], [[1, 2], [1, 2, 3]]);
  c.hand(
    "dataMeter.formatAllowance",
    // 0.25 GB and the like sit exactly between two tenths.
    ...[0, 1, 49_999_999, 50_000_000, 250_000_000, 750_000_000, 1.25e9, 1.35e9, 2.75e9, 5e9, 999_949_999_999, 999_950_000_000, 1e12 - 1, 1e12, 1.005e12, 1.125e12, 1.375e12, 2.5e12, 1e15].map((bytes) => [bytes]),
  );
  c.random("dataMeter.formatAllowance", 100, (rng) => [rng.chance(0.5) ? rng.int(0, 4e12) : rng.int(0, 400) * 2.5e8]);
  for (const op of ["dataMeter.splitDuration", "dataMeter.formatDuration"]) {
    c.hand(op, ...[0, -1, -90_000, 29_999, 30_000, 90_000, 150_000, 3_569_999, 3_570_000, HOUR, HOUR + MINUTE, 24 * HOUR].map((ms) => [ms]));
    c.random(op, 60, (rng) => [rng.chance(0.5) ? rng.int(0, 200) * 30_000 : rng.int(0, 2 * DAY)]);
  }

  const queries = [
    "", "cycle=daily", "cycle=once", "cycle=weekly", "cycle=weekly&weekday=0", "cycle=weekly&weekday=9",
    "cycle=weekly&weekday=-2", "cycle=weekly&weekday=2.5", "cycle=weekly&weekday=", "cycle=weekly&weekday=+",
    "cycle=weekly&weekday=mon", "cycle=weekly&weekday=%203%20", "cycle=monthly&day=31", "cycle=monthly&day=0",
    "cycle=monthly&day=32", "cycle=monthly&day=1e1", "cycle=monthly", "cycle=billing&day=5", "cycle=billing&day=NaN",
    "cycle=billing&day=Infinity", "cycle=billing&day=.5", "cycle=custom", "cycle=custom&days=0", "cycle=custom&days=-3",
    "cycle=custom&days=7&start=1700000000000", "cycle=custom&days=7.5&start=", "cycle=yearly", "cycle=Daily",
    "day=3&cycle=monthly&day=9", "cycle=daily&cycle=once",
  ];
  c.hand("dataMeter.cycleFromParams", ...queries.map((query) => [query, NOW]));

  const kinds: Json[] = [
    { kind: "daily" },
    ...[0, 1, 4, 5, 6].map((weekday) => ({ kind: "weekly", weekday })),
    ...[1, 9, 29, 30, 31].map((day) => ({ kind: "monthly", day })),
    { kind: "billing", day: 31 },
    { kind: "custom", days: 30, startMs: NOW },
    { kind: "once" },
  ];
  for (const kind of kinds) c.hand("dataMeter.periodBounds", ...awkwardMoments().map((ms) => [kind, ms]));
  c.random("dataMeter.periodBounds", 200, (rng) => {
    const now = moment(rng);
    return [cycle(rng, now), now];
  });

  for (const op of ["restoredRule", "usageBytes", "announcesAsGroup", "announcementSubject", "countdownStartMs", "windowShut", "ruleHoldsDevice", "ruleKey"])
    c.random(`dataMeter.${op}`, 100, (rng) => {
      const made = rule(rng, NOW);
      // A one-off's endless period comes back from JSON as null.
      if (op === "restoredRule" && rng.chance(0.4)) made.periodEndMs = null;
      return [made];
    });
  for (const op of ["countdownLeftMs", "countdownSpent"]) c.random(`dataMeter.${op}`, 150, (rng) => [rule(rng, NOW), NOW]);
  for (const op of ["chargedBytes", "allocationSpent"]) c.random(`dataMeter.${op}`, 150, (rng) => [rule(rng, NOW), usageMap(rng)]);
  c.random("dataMeter.ruleSpent", 200, (rng) => [rule(rng, NOW), NOW, usageMap(rng)]);
  c.random("dataMeter.sharedUsageByGroup", 80, (rng) => [rng.list(0, 6, () => rule(rng, NOW))]);

  c.random("dataMeter.evaluateMeters", 250, (rng) => {
    const now = moment(rng);
    const rules = rng.list(0, 5, () => rule(rng, now));
    return [rules, rng.some(DEVICE_KEYS).map((key) => reading(rng, key)), now];
  });
  // Rules as the original stored them, whose day or week ends a fixed number of
  // hours after it began, met by a poll around that end.
  c.random("dataMeter.evaluateMeters", 80, (rng) => {
    const now = moment(rng);
    const rules = rng.list(1, 3, () => {
      const kind = rng.pick([{ kind: "daily" }, { kind: "weekly", weekday: rng.int(0, 6) }]);
      const at = new Date(now);
      const back = kind.kind === "daily" ? rng.int(0, 1) : rng.int(0, 7);
      const periodStartMs = new Date(at.getFullYear(), at.getMonth(), at.getDate() - back).getTime();
      return { ...rule(rng, now), cycle: kind, periodStartMs, periodEndMs: periodStartMs + (kind.kind === "daily" ? 1 : 7) * DAY };
    });
    return [rules, rng.some(DEVICE_KEYS).map((key) => reading(rng, key)), now];
  });
  c.random("dataMeter.collapseGroupAnnouncements", 80, (rng) => [
    rng.list(0, 6, () => {
      const made = rule(rng, NOW);
      return { kind: rng.pick(["reached", "expired"]), clientKey: made.clientKey, usageBytes: rng.int(0, 1e9), atMs: NOW, rule: made };
    }),
  ]);
  c.random("dataMeter.createRule", 150, (rng) => [terms(rng, moment(rng))]);
  c.random("dataMeter.upsertRule", 250, (rng) => {
    const now = moment(rng);
    const input = { ...terms(rng, now), ...rng.maybe(0.4, "chargedBytes", rng.pick([0, 1e9, 6e9])) };
    if (rng.chance(0.1)) return [undefined, input];
    const existing = rule(rng, now);
    // Unchanged cycles and timetables are left running, so ask about those too.
    if (rng.chance(0.5)) (input as Json).cycle = existing.cycle;
    if (rng.chance(0.4)) (input as Json).schedule = existing.schedule;
    return [existing, input];
  });
  c.random("dataMeter.restartCycle", 150, (rng) => {
    const now = moment(rng);
    return [rule(rng, now), now];
  });

  c.hand("dataMeterAlert.dataLimitAlertKey", ["111"], ["group:group-a"], [""]);
  c.random("dataMeterAlert.dataLimitAlertSpec", 120, (rng) => [
    rule(rng, NOW),
    "Living room TV",
    rng.pick([undefined, {}, { advice: "alerts.dataLimit.connectAdvice" }, { groupName: "Kids" }, { groupName: "", advice: "alerts.dataLimit.connectAdvice" }]),
  ]);

  scheduleCases(c);
  pauseCases(c);
  groupCases(c);
}

function scheduleCases(c: Collector): void {
  // Set for an hour the clocks may skip or repeat, across midnight, all day.
  const windows = [[90, 150], [120, 180], [1320, 120], [0, 1440], [0, 0], [1380, 60], [960, 1200]];
  const everyDay = [0, 1, 2, 3, 4, 5, 6];
  const nearChanges = awkwardMoments();
  for (const op of ["schedule.scheduleGoverns", "schedule.blockedAt", "schedule.scheduleSegment"]) {
    for (const [index, ms] of nearChanges.entries()) {
      const [startMinute, endMinute] = windows[index % windows.length];
      c.add("hand", op, { mode: index % 2 ? "allow" : "block", windows: [{ weekdays: index % 3 ? everyDay : [0, 5], startMinute, endMinute }] }, ms);
    }
    c.add("hand", op, { mode: "allow", windows: [] }, NOW);
    c.add("hand", op, { mode: "block", windows: [{ weekdays: [], startMinute: 0, endMinute: 60 }] }, NOW);
    c.random(op, 200, (rng) => {
      const now = moment(rng);
      return [schedule(rng, now), now];
    });
  }
  c.hand("schedule.scheduleActive", [undefined], [{ mode: "allow", windows: [] }], [{ mode: "allow", windows: [{ weekdays: [1], startMinute: 1, endMinute: 2 }] }]);
  c.random("schedule.formatScheduleParam", 80, (rng) => [schedule(rng, NOW)]);
  c.hand(
    "schedule.parseScheduleParam",
    ...[
      null, "", "allow", "deny;1@0-60", "allow;", "allow;1@0-60", "block;12345@960-1200;06@540-1260", "allow;~2026-07-01..2026-07-03@60-120",
      "allow;1~2026-07-01..@60-120", "allow;1~..2026-07-03@60-120", "allow;1~2026-7-1..x@60-120", "allow;~..@60-120", "allow;~@60-120",
      "allow;@60-120", "allow;1@60", "allow;1@", "allow;1", "allow;1@-60", "allow;1@60-", "allow;1@a-b", "allow;1@60-90-100", "allow;1@60-120@5",
      "allow;1 2@60-120", "allow;1189x@60-120", "allow;17@60-120", "allow;7@60-120", "allow;1@59.4-120.6", "allow;1@59.5-120.4", "allow;1@60-9999", "allow;1@60-120;bad;2@1-2", "Allow;1@60-120",
      "allow;6543210@1320-120", "block;1@1e2-2e2",
      "allow; 1@60-120", "allow;1\t5 @60-120", "allow; @60-120", "allow; ~2026-07-01..@60-120", "allow;1@ -120", "allow;1@60- ", "allow;1@-", "allow;1@ 60 - 120 ", "allow;1@-60;2@5-9", "block;1@\u00a0-60",
      "allow;0@0-0", "allow;01@0-60",
    ].map((value) => [value]),
  );
  c.random("schedule.parseScheduleParam", 100, (rng) => {
    const text = c.oracle.call("schedule.formatScheduleParam", schedule(rng, NOW, 1)) as string;
    const blank = rng.pick([" ", "\t", "  "]);
    // A blank among the weekdays, or in place of a start or an end or beside it.
    return [
      rng.pick([
        text.replace(/;(\d?)/, `;$1${blank}`),
        text.replace(/@\d+/, rng.pick(["@", `@${blank}`])),
        text.replace(/-\d+(;|$)/, `-${rng.pick(["", blank])}$1`),
        text.replace(/@(\d+)/, `@${blank}$1${blank}`),
      ]),
    ];
  });
  c.random("schedule.parseScheduleParam", 80, (rng) => [c.oracle.call("schedule.formatScheduleParam", schedule(rng, NOW))]);
}

function pause(rng: Rng, clientKey: string): Json {
  return {
    clientKey,
    state: rng.pick(["none", "pending", "applied", "failed"]),
    ...rng.maybe(0.8, "checkedMs", NOW - rng.pick([0, 59_999, 60_000, 60_001])),
    ...rng.maybe(0.7, "attempted", rng.pick(["pause", "release"])),
    ...rng.maybe(0.2, "error", "router said no"),
    ...rng.maybe(0.4, "confirmedMs", NOW - 5_000),
    ...rng.maybe(0.25, "overridden", rng.chance(0.85)),
  };
}
const pauses = (rng: Rng): Map<string, Json> =>
  new Map(rng.shuffle(rng.some(DEVICE_KEYS, 0.7)).map((key) => [key, pause(rng, key)]));

function pauseCases(c: Collector): void {
  const rules = (rng: Rng) => rng.list(0, 5, () => rule(rng, NOW));
  const blocked = (rng: Rng) => new Map(rng.some(DEVICE_KEYS, 0.7).map((key) => [key, rng.chance(0.5)]));
  c.random("devicePause.deviceHeld", 100, (rng) => [rules(rng), rng.pick(DEVICE_KEYS)]);
  c.random("devicePause.devicesOwedPause", 80, (rng) => [rules(rng)]);
  c.random("devicePause.pausesOwed", 200, (rng) => [rules(rng), pauses(rng), NOW, 60_000]);
  c.random("devicePause.releasesOwed", 200, (rng) => [rules(rng), pauses(rng), NOW, 60_000]);
  c.random("devicePause.clearSettledOverrides", 120, (rng) => [pauses(rng), rules(rng)]);
  c.random("devicePause.blocksLanded", 100, (rng) => [pauses(rng), blocked(rng)]);
  c.random("devicePause.releasedByHand", 100, (rng) => [pauses(rng), blocked(rng)]);
  c.random("devicePause.forgetSettled", 100, (rng) => [pauses(rng), rules(rng)]);
  c.random("devicePause.notePause", 100, (rng) => {
    const held = pauses(rng);
    const key = rng.pick(DEVICE_KEYS);
    const { clientKey: _key, ...next } = rng.chance(0.3) && held.has(key) ? held.get(key)! : pause(rng, key);
    return [held, key, next];
  });
}

function group(rng: Rng, groupId: string, now: number): Json {
  return {
    groupId,
    name: "Kids",
    memberKeys: rng.shuffle(rng.some(DEVICE_KEYS, 0.6)),
    allocationBytes: rng.pick([0, 1e9, 5e9]),
    autoPause: rng.chance(0.6),
    cycle: cycle(rng, now),
    mode: rng.pick(["pooled", "perMember"]),
    ...rng.maybe(0.4, "countdownMs", rng.pick([1, HOUR, 24 * HOUR])),
    ...rng.maybe(0.3, "schedule", schedule(rng, now)),
    updatedMs: now - rng.int(0, 3),
    createdMs: now - DAY,
  };
}

function groupCases(c: Collector): void {
  c.random("deviceGroup.groupsForDevice", 80, (rng) => [
    ["group-a", "group-b", "group-c"].map((id) => group(rng, id, NOW)),
    rng.pick(DEVICE_KEYS),
  ]);
  c.random("deviceGroup.projectGroupRules", 200, (rng) => {
    const now = moment(rng);
    const groups = rng.some(["group-a", "group-b"], 0.8).map((id) => group(rng, id, now));
    let rules = rng.list(0, 4, () => rule(rng, now));
    const counters = rng.some(DEVICE_KEYS, 0.7).map((key) => reading(rng, key));
    // Usually the rules in hand are the ones an earlier pass wrote, with a term
    // or two edited since.
    if (rng.chance(0.6)) {
      rules = c.oracle.call("deviceGroup.projectGroupRules", { groups: structuredClone(groups), rules, counters, nowMs: now - HOUR }) as Json[];
      if (rng.chance(0.6) && groups.length > 0) {
        const edited = rng.pick(groups);
        Object.assign(edited, rng.pick<Json>([
          { allocationBytes: 7e9 }, { autoPause: !edited.autoPause }, { mode: edited.mode === "pooled" ? "perMember" : "pooled" },
          { countdownMs: 2 * HOUR }, { cycle: { kind: "daily" } }, { schedule: schedule(rng, now, 1) }, { memberKeys: DEVICE_KEYS },
        ]));
      }
    }
    return [{ groups, rules, counters, nowMs: now }];
  });
}
