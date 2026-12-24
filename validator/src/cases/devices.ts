import type { Rng } from "../rng.ts";
import { Collector, DAY, HOUR, MINUTE, moment, SECOND } from "./common.ts";

type Json = Record<string, unknown>;
const NOW = 1_783_680_000_000;

export function deviceCases(c: Collector): void {
  odometer(c);
  rates(c);
  history(c);
  addresses(c);
  presence(c);
  networks(c);
  routerWrites(c);
  hosts(c);
}

// ── Data odometer ──────────────────────────────────────────────────────────

const MACS = ["60:74:f4:XX:XX:XX", "aa:bb:cc:XX:XX:XX", "dd:ee:ff:XX:XX:XX"];

function totalState(rng: Rng, now: number, index: number): Json {
  const at = new Date(now);
  const month = at.getFullYear() * 12 + at.getMonth() - rng.pick([0, 0, 0, 1, 7]);
  const lifetimeRx = rng.int(0, 1e11);
  return {
    ...rng.maybe(0.85, "clientId", 100 + index),
    macAddress: rng.pick(MACS),
    ...rng.maybe(0.7, "name", rng.pick(["iPhone", "iphone ", "TV", " "])),
    ...rng.maybe(0.3, "captiveClientId", `cap-${rng.int(1, 3)}`),
    lifetimeRx,
    lifetimeTx: rng.int(0, 1e10),
    monthAnchorRx: rng.pick([0, lifetimeRx, lifetimeRx + 5, Math.floor(lifetimeRx / 2)]),
    monthAnchorTx: 0,
    sinceMs: now - rng.int(0, 20 * DAY),
    lastSeenMs: now - rng.pick([0, 9 * MINUTE, 11 * MINUTE, 20 * DAY, 200 * DAY, 220 * DAY]),
    periodMonth: month,
    ...rng.maybe(0.3, "months", rng.list(1, 6, (i) => ({ periodMonth: month - 6 + i, rxBytes: rng.int(1, 1e9), txBytes: rng.int(0, 1e8) }))),
    prevRx: rng.int(0, 1e6),
    prevTx: rng.int(0, 1e5),
    lastPollMs: rng.pick([0, now - 4 * SECOND, now - HOUR]),
  };
}

function snapshot(rng: Rng, now: number): Json {
  return {
    version: 4,
    totals: rng.list(0, 5, (index) => totalState(rng, now, index)),
    sharedMacs: rng.some(MACS, 0.2),
    ...rng.maybe(0.6, "aliases", rng.list(0, 2, () => [String(rng.int(90, 99)), String(rng.int(98, 104))])),
    ...rng.maybe(0.5, "userMerged", rng.some(["95", "96", "99"], 0.4)),
    ...rng.maybe(0.5, "rejectedPairs", rng.list(0, 2, () => [String(rng.int(100, 102)), String(rng.int(102, 104))])),
  };
}

function odometer(c: Collector): void {
  const op = "clientTotals.ClientTotalsCore";
  c.random(op, 200, (rng) => {
    let now = moment(rng);
    const calls: [string, unknown[]][] = [];
    if (rng.chance(0.5)) calls.push(["loadSnapshot", [snapshot(rng, now)]]);
    const devices = rng.list(1, 4, (index) => ({
      clientId: rng.chance(0.9) ? 100 + index : undefined,
      macAddress: rng.pick(MACS),
      name: rng.pick([undefined, "iPhone", "TV", "", " Tablet"]),
      captive: rng.pick([undefined, undefined, "cap-1", "cap-2"]),
      rx: rng.int(0, 1e6),
      tx: rng.int(0, 1e5),
    }));
    const key = () => rng.pick(["100", "101", "102", "103", "200", "95", ...MACS, "missing"]);
    if (rng.chance(0.2)) calls.push(["seed", [rng.pick(MACS), 5_000, 600, now, "Old name"]]);
    for (let poll = rng.int(1, 12); poll > 0; poll--) {
      const seen = rng.some(devices, 0.85);
      calls.push(["notePoll", [seen.map(({ clientId, macAddress }) => ({ clientId, macAddress }))]]);
      const live = seen.map((device) => (device.clientId === undefined ? device.macAddress : String(device.clientId)));
      for (const device of seen)
        calls.push([
          "observe",
          [
            device.clientId, device.macAddress, device.rx, device.tx, now, device.name, live, device.captive,
            rng.chance(0.2) ? { receivedBytes: rng.int(0, 5_000), sentBytes: rng.int(0, 500) } : undefined,
            rng.chance(0.3) ? "192.168.1.20" : undefined,
          ],
        ]);
      const step = rng.pick([SECOND, 4 * SECOND, 15 * SECOND, 15_001, HOUR, 27 * DAY]);
      now += step;
      for (const device of devices) {
        if (rng.chance(0.12)) [device.rx, device.tx] = [rng.int(0, 9_000), rng.int(0, 900)]; // reassociated
        else if (rng.chance(0.05)) device.rx = Math.floor(device.rx * 0.999); // a glitch, not a restart
        else [device.rx, device.tx] = [device.rx + rng.int(0, 5e6), device.tx + rng.int(0, 5e5)];
        // A factory reset gives the same device a new id.
        if (rng.chance(0.06)) device.clientId = rng.int(200, 203);
      }
      if (rng.chance(0.25)) calls.push(rng.pick<() => [string, unknown[]]>([
        () => ["merge", [key(), key()]],
        () => ["mergeCandidates", [now + HOUR, undefined]],
        () => ["mergeCandidates", [now, rng.pick([0, MINUTE])]],
        () => ["rejectMerge", [key(), key()]],
        () => ["reset", [key(), now]],
        () => ["remove", [key()]],
        () => ["compact", [now + rng.pick([0, 150, 200, 400]) * DAY]],
        () => ["resolveKey", [key()]],
        () => ["resolveLegacyMac", [rng.pick(MACS)]],
        () => ["hasMac", [rng.pick(MACS)]],
        () => ["correctedCounters", [rng.pick([100, 101, undefined]), rng.pick(MACS)]],
        () => ["totals", [key()]],
        () => ["toSnapshot", []],
      ])());
      if (rng.chance(0.02)) calls.push(["clear", []]);
    }
    calls.push(["totals", [undefined]], ["lifetimes", []], ["resolvedAliases", []], ["mergeCandidates", [now + HOUR, undefined]], ["toSnapshot", []]);
    return [{ new: rng.chance(0.7) ? [] : [rng.pick([5_000, 60_000])], calls }];
  });

  mergeStories(c, op);
  adoptionStories(c, op);

  const v3 = { version: 3, totals: [{ clientId: 1, macAddress: MACS[0], rxBytes: 5, txBytes: 6, sinceMs: 1, lastSeenMs: 2, periodMonth: 24318, prevRx: 0, prevTx: 0, lastPollMs: 0 }], sharedMacs: [MACS[1]] };
  c.hand(
    "clientTotals.migrateSnapshot",
    [null], [undefined], [{}], [{ version: 4 }], [{ version: 4, totals: {} }], [{ version: 2, totals: [] }], [{ totals: [] }], [{ version: 5, totals: [], sharedMacs: [] }],
    [v3], [{ ...v3, aliases: [["1", "2"]], rejectedPairs: [["3", "4"]] }], [{ version: 4, totals: [], sharedMacs: [], aliases: [] }],
  );
  c.random("clientTotals.migrateSnapshot", 40, (rng) => {
    const { version: _version, totals, ...rest } = snapshot(rng, NOW);
    if (rng.chance(0.4)) return [{ version: 4, totals, ...rest }];
    const older = (totals as Json[]).map(({ lifetimeRx, lifetimeTx, monthAnchorRx: _rx, monthAnchorTx: _tx, ...state }) => ({ ...state, rxBytes: lifetimeRx, txBytes: lifetimeTx }));
    return [{ version: 3, totals: older, ...rest }];
  });
}

/** Two or three buckets with a past, folded together and asked about afterwards. */
function mergeStories(c: Collector, op: string): void {
  c.random(op, 120, (rng) => {
    const now = moment(rng);
    const local = new Date(now);
    const month = local.getFullYear() * 12 + local.getMonth();
    const monthStart = (back: number) => new Date(local.getFullYear(), local.getMonth() - back, 1).getTime();
    const totals = [100, 101, 102].map((clientId) => {
      const lifetimeRx = rng.int(1_000, 1e9);
      const lifetimeTx = rng.int(1_000, 1e8);
      const counted = rng.int(0, 1e6);
      return {
        clientId,
        macAddress: rng.pick(MACS),
        ...rng.maybe(0.8, "name", rng.pick(["TV", " tv ", "iPhone"])),
        lifetimeRx,
        lifetimeTx,
        monthAnchorRx: rng.int(0, lifetimeRx),
        monthAnchorTx: rng.int(0, lifetimeTx),
        sinceMs: now - rng.int(0, 20 * DAY),
        lastSeenMs: rng.chance(0.4) ? monthStart(rng.int(0, 14)) + rng.pick([-1, 0, 0, 1]) : now - rng.pick([0, 1, 10 * MINUTE - 1, 10 * MINUTE, 10 * MINUTE + 1, DAY]),
        periodMonth: month - (rng.chance(0.75) ? 0 : 1),
        prevRx: counted,
        prevTx: counted,
        lastPollMs: now - rng.pick([0, 1, 4, SECOND]),
        ...rng.maybe(0.7, "months", rng.some([1, 2, 3, 4, 5, 9, 11, 12, 13], 0.6).sort((a, b) => b - a).map((back) => ({ periodMonth: month - back, rxBytes: rng.int(0, 1e9), txBytes: rng.int(0, 1e8) }))),
      };
    });
    const key = () => rng.pick(["100", "101", "102"]);
    const calls: [string, unknown[]][] = [["loadSnapshot", [{ version: 4, totals, sharedMacs: [], aliases: [] }]]];
    for (let step = rng.int(2, 7); step > 0; step--)
      calls.push(rng.pick<() => [string, unknown[]]>([
        () => ["rejectMerge", [key(), key()]],
        () => ["merge", [key(), key()]],
        () => ["mergeCandidates", [now, undefined]],
        () => ["mergeCandidates", [now + rng.pick([0, 1, HOUR]), rng.pick([0, 1, 10 * MINUTE])]],
        () => ["resolveKey", [key()]],
        () => {
          // A restarted counter counts whole only up to what the link could carry.
          const device = rng.pick(totals);
          const gap = now - device.lastPollMs + rng.pick([0, 1, 4]);
          const most = gap * 312_500;
          const counter = rng.pick([device.prevRx, device.prevRx - 1, device.prevRx + 1, most, most + 1, most - 1]);
          return ["observe", [device.clientId, device.macAddress, Math.max(0, counter), Math.max(0, rng.pick([counter, device.prevTx])), device.lastPollMs + gap, undefined, ["100", "101", "102"], undefined, undefined, undefined]];
        },
        () => ["correctedCounters", [rng.int(100, 102), rng.pick(MACS)]],
      ])());
    if (rng.chance(0.4)) calls.push(["compact", [now]]);
    calls.push(["totals", [undefined]], ["mergeCandidates", [now, 0]], ["resolvedAliases", []], ["toSnapshot", []]);
    return [{ new: [], calls }];
  });
}

/**
 * A device merged into another, whose bucket is then gone: its next reading is
 * filed under the other's key, not its own. Then it comes back with a new id.
 */
function adoptionStories(c: Collector, op: string): void {
  const observe = (clientId: number, mac: string, counter: number, at: number, live: number[], captive?: string): [string, unknown[]] => [
    "observe",
    [clientId, mac, counter, counter * 2, NOW + at * SECOND, undefined, live.map(String), captive],
  ];
  const asked: [string, unknown[]][] = [
    ["lifetimes", []], ["resolvedAliases", []], ["resolveKey", ["100"]], ["resolveKey", ["101"]], ["totals", [undefined]], ["totals", ["101"]], ["resolveLegacyMac", ["aa"]], ["toSnapshot", []],
  ];
  const merged = (totals: Json[] = []): [string, unknown[]] => [
    "loadSnapshot",
    [{ version: 4, totals, sharedMacs: [], aliases: [["100", "101"]], userMerged: ["100"] }],
  ];
  const seen: [string, unknown[]][] = [observe(100, "aa", 10, 0, [100]), observe(100, "aa", 50, 4, [100])];
  const back = observe(200, "aa", 60, 9, [200]);
  const held = { clientId: 100, macAddress: "aa", lifetimeRx: 777, lifetimeTx: 77, monthAnchorRx: 0, monthAnchorTx: 0, sinceMs: NOW, lastSeenMs: NOW - HOUR, periodMonth: 24_318, prevRx: 0, prevTx: 0, lastPollMs: 0 };
  const stories: [string, unknown[]][][] = [
    [merged(), ...seen, back],
    [merged(), ...seen, back, observe(200, "aa", 90, 13, [200]), ["reset", ["200", NOW + 14 * SECOND]], observe(200, "aa", 95, 17, [200])],
    // Told by the router's own hash, at another address.
    [merged(), observe(100, "aa", 10, 0, [100], "cap"), observe(200, "bb", 60, 9, [200], "cap")],
    // Again and again, and the old id turning up once more.
    [merged(), ...seen, back, observe(300, "aa", 70, 13, [300]), observe(100, "aa", 80, 17, [100])],
    [merged(), ...seen, back, observe(101, "aa", 5, 13, [101, 200])],
    [merged(), ...seen, back, ["remove", ["200"]], observe(200, "aa", 80, 13, [200])],
    [merged(), ...seen, back, ["mergeCandidates", [NOW + HOUR, 0]], ["merge", ["101", "200"]]],
    // Still live under the old id, so not adopted.
    [merged(), ...seen, observe(200, "aa", 60, 9, [100, 200])],
    // As the app gets there: a merge, then the survivor's record deleted.
    [observe(100, "aa", 10, 0, [100]), observe(101, "bb", 10, 0, [101]), ["merge", ["100", "101"]], ["remove", ["101"]], ...seen, back],
    // Other keys that led to the one it was filed under, or to its own.
    [["loadSnapshot", [{ version: 4, totals: [], sharedMacs: [], aliases: [["98", "100"], ["99", "101"], ["100", "101"], ["97", "99"]], userMerged: ["100"] }]], ...seen, back, ["resolveKey", ["97"]], ["resolveKey", ["98"]], ["resolveKey", ["99"]]],
    // The key it was filed under reporting for itself, asked about at each step.
    [merged(), ...seen, ["resolveKey", ["100"]], back, ["resolvedAliases", []], observe(101, "bb", 5, 13, [101, 200]), ["resolvedAliases", []], ["correctedCounters", [100, "aa"]], ["merge", ["101", "200"]]],
    // After a restart the entry is filed under its own key, and a second is begun:
    // only the second moves.
    [merged([held]), observe(100, "aa", 10, 0, [100], "cap"), observe(200, "bb", 60, 9, [200], "cap")],
  ];
  c.hand(op, ...stories.map((calls) => [{ new: [], calls: [...calls, ...asked] }]));

  c.random(op, 80, (rng) => {
    let now = moment(rng);
    let counter = rng.int(0, 1e6);
    const calls: [string, unknown[]][] = [];
    const captive = rng.pick([undefined, undefined, "cap-1"]);
    const poll = (id: number, mac: string, others: number[] = []) => {
      counter += rng.int(0, 1e6);
      calls.push(["observe", [id, mac, counter, Math.floor(counter / 9), now, rng.pick([undefined, "TV"]), [id, ...others].map(String), captive]]);
      now += rng.pick([SECOND, 4 * SECOND, 4 * SECOND, 15_001, HOUR]);
    };
    let mac = rng.pick(MACS);
    if (rng.chance(0.5)) {
      const aliases = rng.chance(0.3) ? [["100", "101"], ["101", "102"]] : [["100", "101"]];
      calls.push(["loadSnapshot", [{ version: 4, totals: [], sharedMacs: rng.some(MACS, 0.05), aliases, userMerged: ["100"] }]]);
    } else {
      poll(100, mac);
      poll(101, rng.pick(MACS));
      calls.push(["merge", ["100", "101"]], rng.chance(0.8) ? ["remove", ["101"]] : ["clear", []]);
    }
    for (let left = rng.int(1, 3); left > 0; left--) poll(100, mac);
    for (let id = 200; id < 200 + rng.int(1, 3); id++) {
      if (captive && rng.chance(0.5)) mac = rng.pick(MACS);
      for (let left = rng.int(1, 3); left > 0; left--) poll(id, mac, rng.chance(0.15) ? [100] : []);
      if (rng.chance(0.2)) poll(rng.pick([100, 101]), mac, [id]);
      if (rng.chance(0.3))
        calls.push(rng.pick<[string, unknown[]]>([["remove", ["101"]], ["resolvedAliases", []], ["resolveKey", ["101"]], ["merge", ["101", String(id)]], ["merge", [String(id), "101"]], ["compact", [now + 220 * DAY]], ["mergeCandidates", [now + HOUR, 0]], ["reset", ["101", now]]]));
    }
    calls.push(["lifetimes", []], ["resolvedAliases", []], ["totals", [undefined]], ["totals", ["101"]], ["resolveLegacyMac", [mac]], ["toSnapshot", []]);
    return [{ new: [], calls }];
  });
}

function rates(c: Collector): void {
  c.random("throughputTracker.ThroughputTracker", 150, (rng) => {
    const calls: [string, unknown[]][] = [];
    const counters = new Map(MACS.map((mac) => [mac, { rxBytes: rng.int(0, 1e6), txBytes: rng.int(0, 1e5) }]));
    let now = NOW;
    for (let poll = rng.int(3, 25); poll > 0; poll--) {
      for (const mac of rng.some(MACS, 0.8)) {
        const held = counters.get(mac)!;
        if (rng.chance(0.6)) held.rxBytes += rng.int(1, 3e7);
        if (rng.chance(0.5)) held.txBytes += rng.int(1, 3e6);
        if (rng.chance(0.05)) held.rxBytes = 10;
        calls.push(["rates", [mac, rng.chance(0.05) ? undefined : { ...held }, now, { downMbps: 1.5, upMbps: 0.25 }]]);
      }
      if (rng.chance(0.08)) calls.push(["retain", [rng.some(MACS, 0.6)]]);
      now += rng.pick([1_000, 1_004, 1_005, 1_507, 1_508, 2_009, 2_010, 3_000, 15_000, 15_001]);
    }
    return [{ new: [], calls }];
  });
}

function history(c: Collector): void {
  c.hand("clientUsage.usageKey", [1, "aa"], [0, "aa"], [undefined, "aa"], [undefined, undefined], [4294967295, undefined]);
  c.random("clientHistory.foldMinuteCollisions", 100, (rng) => [
    rng.list(0, 12, () => ({
      ...rng.maybe(0.9, "key", rng.pick(["1", "2"])),
      macAddress: rng.pick(MACS),
      minute: 1_783_680_000 + 60 * rng.int(0, 3),
      downMbps: rng.pick([0.0005, 1.0015, rng.float(0, 200)]),
      upMbps: rng.float(0, 30),
      ...rng.maybe(0.6, "downPeakMbps", rng.float(0, 300)),
      ...rng.maybe(0.6, "upPeakMbps", rng.float(0, 60)),
    })),
  ]);
  c.hand(
    "dishClient.throughputMbps",
    [undefined], [{}], [{ throughputMbpsLast15sAvg: "NaN", throughputMbpsLast1mAvg: 4 }], [{ throughputMbpsLast15sAvg: 0, throughputMbpsLast1mAvg: 4 }],
    [{ throughputMbpsLast1mAvg: 2.5 }], [{ throughputMbpsLast15sAvg: "NaN", throughputMbpsLast1mAvg: "NaN" }], [{ throughputMbpsLast15sAvg: 7.25 }],
  );
  c.hand(
    "dishClient.clientHasCounters",
    [{}], [{ rxStatsValid: true }], [{ txStatsValid: true }], [{ rxStatsValid: false, txStatsValid: false }], [{ rxStats: {} }], [{ rxStats: { bytes: "0" } }], [{ txStats: { bytes: "12" } }],
    [{ txStats: { rateMbps: 5 } }],
  );
}

// ── Addresses ──────────────────────────────────────────────────────────────

const ADDRESSES = [
  "", " ", "192.168.1.1", " 192.168.1.1 ", "192.168.1.1/24", "192.168.01.1", "192.168.1.256", "192.168.1", "1.2.3.4.5", "0.0.0.0", "255.255.255.255",
  "::1", "::", "[::1]", "[192.168.1.1]", "[ fd00::1 ]", "fe80::1%en0", "FE80::1%EN0", "2001:DB8::1", "2001:db8:0:0:0:0:0:1", "2001:db8::1::2", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7",
  "1:2:3:4:5:6:7:8:9", "1:2:3:4::5:6:7:8", "12345::1", "g::1", "::ffff:192.168.1.1", ":::", ":", "1:", "::1:", "fd00:1:2:3::/64", "2a0d:3344:1:2:3:4:5:6/64", "router.local", "http://192.168.1.1",
  "192.168.1.-1", "1e1.1.1.1", "%en0", "fd00::1%", "[::1", "::1]",
  // More than eight groups around a "::" trips the original's own arithmetic.
  "1:2:3:4:5::6:7:8:9", "::1:2:3:4:5:6:7:8:9", "1:2:3:4:5:6:7:8:9::", "[1:2:3:4:5::6:7:8:9]", "1:2:3:4:5::6:7:8:9%en0", "g:2:3:4:5::6:7:8:9", "::1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7::8",
];

const address = (rng: Rng): string => {
  if (rng.chance(0.15)) return rng.pick(ADDRESSES);
  if (rng.chance(0.4)) return Array.from({ length: 4 }, () => rng.pick([0, 1, 10, 168, 192, 254, 255, 256])).join(".");
  const hex = () => rng.int(0, 0xffff).toString(16);
  const first = rng.pick(["fd00", "fc12", "fe80", "febf", "fec0", "ff02", "2001", "3fff", "4000", "1fff", "0", hex()]);
  const groups = [first, ...Array.from({ length: rng.chance(0.1) ? 9 : 7 }, hex)];
  if (rng.chance(0.5)) groups.splice(rng.int(1, 4), rng.int(1, 4), "");
  const text = groups.join(":") + (rng.chance(0.1) ? "%eth0" : "");
  return rng.chance(0.3) ? text.toUpperCase() : text;
};

const cidr = (rng: Rng): string =>
  `${rng.pick(["192.168.1.7", "192.168.4.20", "192.168.5.3", "10.0.3.4", "10.3.255.1", "10.4.0.1", "172.16.0.5", address(rng)])}/${rng.pick([8, 16, 24, 32, 64])}`;

function addresses(c: Collector): void {
  for (const op of ["ipAddress.expandIpv6", "ipAddress.normalizeIpAddress"]) {
    c.hand(op, ...ADDRESSES.map((text) => [text]));
    c.random(op, 200, (rng) => [address(rng)]);
  }
  c.hand("ipAddress.originFor", ["192.168.1.1", 9001], ["fd00::1", 9201], ["", 1]);
  for (const op of ["dishEndpoint.dishOriginFrom", "dishEndpoint.dishHandleUrlFrom"])
    c.hand(op, [undefined], [null], ...ADDRESSES.map((text) => [text]));
  c.random("routerEndpoint.routerAddressesFrom", 120, (rng) => [rng.list(0, 5, () => address(rng))]);
  // The edges of each range of prefixes, one address at a time.
  c.hand("routerEndpoint.routerAddressesFrom", ...["::1", "::", "1::1", "fbff::1", "fc00::1", "fdff::1", "fe00::1", "fe7f::1", "fe80::1", "febf::1", "fec0::1", "feff::1", "ff00::1", "1fff::1", "2000::1", "3fff::1", "4000::1"].map((text) => [[text]]));
  c.hand("routerEndpoint.presetRouterAddress", ...["", "192.168.1.7", "192.168.1.7/24", "192.168.1.7/16", "10.0.200.3/16", "10.2.1.1/24", "10.4.0.1/16", "fd00::5/64", "192.168.1.300/24"].map((text) => [text]));
  c.random("routerEndpoint.presetRouterAddress", 120, (rng) => [cidr(rng)]);
  c.random("routerEndpoint.routerOriginsFrom", 150, (rng) => [
    rng.list(0, 5, () => (rng.chance(0.6) ? cidr(rng) : address(rng))),
    rng.pick([undefined, null, "", "bad", "192.168.7.1", "fd00::9", rng.pick(ADDRESSES.slice(0, -1))]),
  ]);
}

// ── Who is there ───────────────────────────────────────────────────────────

function presence(c: Collector): void {
  const seen = (rng: Rng): Json =>
    rng.maybe(0.85, "lastSeen", rng.pick([`${NOW}000000`, `${NOW - 59_999}000000`, `${NOW - 60_000}000000`, `${NOW - 60_001}000000`, `${NOW + 9_000}000000`, "0", "-5", "junk", ""]));
  const dish = (rng: Rng): Json | null => {
    if (rng.chance(0.05)) return null;
    return {
      ...rng.maybe(0.5, "connectedRouters", rng.some(["Router-B", "", "Router-A"], 0.7)),
      ...rng.maybe(
        0.75,
        "downstreamRouters",
        // Written out of alphabetical order: the original keeps the dish's order.
        Object.fromEntries(rng.shuffle(rng.some(["Router-C", "Router-A", "Router-B"], 0.6)).map((id) => [id, { ...rng.maybe(0.8, "role", rng.pick(["CONTROLLER", "BYPASSED", "bypassed", "REPEATER", ""])), ...seen(rng) }])),
      ),
    };
  };
  for (const op of ["routerPresence.freshDownstreamRouterIds", "routerPresence.routerPresence"]) {
    c.hand(op, [null, NOW], [{}, NOW], [{ connectedRouters: ["Router-A", ""] }, NOW], [{ connectedRouters: ["Router-A"], downstreamRouters: {} }, NOW]);
    c.random(op, 200, (rng) => [dish(rng), NOW]);
  }
  c.hand("routerPresence.isBypassedRole", [undefined], [""], ["BYPASSED"], ["bypassed"], ["Bypassed "], ["CONTROLLER"]);
  c.hand("routerPresence.routerSilenceExpected", [null], ["present"], ["bypassed"], ["absent"]);
}

function hosts(c: Collector): void {
  const envs = [
    {}, { HOST_LAN_IP: "" }, { HOST_LAN_IP: " , " }, { HOST_LAN_IP: "192.168.1.5" }, { HOST_LAN_IP: "192.168.1.5/24, FD00::5/64,192.168.1.5/16" },
    { HOST_LAN_IP: "::FFFF:192.168.1.5/24" }, { HOST_MAC: "AA:BB:CC:DD:EE:FF, aa:bb:cc:dd:ee:ff" }, { HOST_LAN_IP: "10.0.0.2", HOST_MAC: "11:22:33:44:55:66" }, { PATH: "/bin" },
  ];
  c.hand("hostNetworkIdentity.identityFromEnv", ...envs.map((env) => [env]));
  c.hand("hostNetworkIdentity.routerSearchAddressesFromEnv", ...envs.map((env) => [env]));
  // With nothing set it falls back to this machine's own interfaces, so only the set ones.
  c.hand("hostNetworkIdentity.resolveHostIdentity", ...envs.filter((env) => /\w/.test(`${env.HOST_LAN_IP ?? ""}${env.HOST_MAC ?? ""}`)).map((env) => [env]));

  c.hand("locale.isSupportedLocale", ...["en", "es", "fr", "de", "pt", "nl", "EN", "", null, undefined, 4].map((value) => [value]));
  c.hand("locale.localeFromLanguageTags", ...[[], ["pt-BR"], ["nl-NL", "de-AT"], [undefined, "FR"], ["", "xx"], ["en_US"], ["-de", "es-419"]].map((tags) => [tags]));
}

// ── Router networks ────────────────────────────────────────────────────────

const SSIDS = ["STARLINK", "Home", "Home 2.4", "Café", "Guest", "x".repeat(32), "é".repeat(16)];
const DOTS = "••••••••";

function network(rng: Rng, index: number): Json {
  const ssid = rng.pick(SSIDS);
  const split = rng.chance(0.25) ? `${ssid} 2` : ssid;
  const auth = rng.pick(["authWpa2", "authWpa2", "authWpa3", "authWpa2Wpa3", "authOpen"]);
  const hidden = rng.chance(0.2);
  return {
    ...rng.maybe(0.95, "ipv4", ["192.168.1.1/24", "192.168.2.1/24", "10.0.0.1/16", "192.168.3.1/24", "172.16.0.1/24"][index]),
    ...rng.maybe(0.96, "domain", rng.chance(0.95) ? (index === 0 ? "lan" : `lan${index}`) : ""),
    ...rng.maybe(0.6, "vlan", rng.pick([100, 200, 300, 0])),
    ...rng.maybe(0.2, "guest", rng.chance(0.9)),
    ...rng.maybe(0.1, "disableWhenOffline", rng.chance(0.9)),
    ...rng.maybe(0.05, rng.pick(["clientIsolation", "captivePortal", "sandboxEnabled", "landing", "internal"]), rng.chance(0.8)),
    dhcpv4Start: 20,
    ...rng.maybe(0.97, "basicServiceSets", rng.chance(0.03) ? [] :
      ["RF_2GHZ", "RF_5GHZ", "RF_5GHZ_HIGH"].slice(0, rng.int(1, 3)).map((band) => ({
        bssid: "aa:bb:cc:00:00:01",
        ssid: band === "RF_2GHZ" ? split : rng.chance(0.03) ? "Odd one" : ssid,
        ...rng.maybe(0.97, "band", band),
        ifaceName: "wlan0",
        ...rng.maybe(0.5, "hidden", rng.chance(0.03) ? !hidden : hidden),
        [auth]: auth === "authOpen" ? {} : { ...rng.maybe(0.98, "password", DOTS), pmf: true },
      }))),
  };
}
const networkList = (rng: Rng): Json[] => rng.list(0, 5, (index) => network(rng, index)).slice(0, 5);

const password = (rng: Rng): string =>
  rng.chance(0.85) ? rng.pick(["correct horse", "12345678", "p@ss word!"]) : rng.pick(["short", DOTS, "pässword1", "x".repeat(63), "x".repeat(64), "😀😀😀😀", "tab\tpassword"]);

function change(rng: Rng, held: Json[]): Json {
  const domains = [...held.map((item) => item.domain).filter((domain) => typeof domain === "string"), ...(rng.chance(0.1) ? ["lan9"] : [])];
  const removable = domains.length > 1 && rng.chance(0.8) ? domains.slice(1) : domains;
  const domain = domains.length > 0 ? rng.pick(removable) : "lan";
  const action = rng.pick(["edit", "edit", "add", "remove"]);
  if (action === "remove") return { action, domain };
  const ssid = rng.chance(0.85) ? rng.pick([" Fresh ", "Brand new", "Café 2"]) : rng.pick([...SSIDS, "", "é".repeat(17)]);
  return {
    action,
    ...(action === "edit" ? { domain } : {}),
    ssid,
    splitSsid: rng.chance(0.9) ? rng.pick([null, null, `${ssid} 2`]) : rng.pick([ssid, " "]),
    hidden: rng.chance(0.3),
    mode: rng.chance(0.97) ? rng.pick(["default", "guest", "auto"]) : "other",
    password: password(rng),
    ...(action === "edit" ? rng.maybe(0.3, "subnet", rng.pick(["192.168.4.1/24", "10.3.0.1/16", "10.2.0.1/16", "192.168.2.1/24", "192.168.9.1/24"])) : {}),
  };
}

function networksUpdate(c: Collector, rng: Rng, held: Json[]): Json {
  const wanted = change(rng, held);
  const needed = c.oracle.call("routerNetworks.passwordsNeeded", held, wanted) as Json[];
  const typed = needed.map((entry) => ({ ...entry, password: rng.chance(0.96) ? "correct horse" : password(rng) }));
  if (rng.chance(0.06)) typed.pop();
  if (rng.chance(0.04) && typed.length > 0) (typed[0] as Json).ssid = "Renamed since";
  return { kind: "networks", change: wanted, currentPasswords: typed };
}

/** Mostly well-formed networks, so that most writes get as far as being built. */
function tidyNetworks(rng: Rng): Json[] {
  return Array.from({ length: rng.int(1, 4) }, (_, index) => {
    const ssid = `Net ${index}`;
    const split = rng.chance(0.3) ? `${ssid} slow` : ssid;
    const hidden = rng.chance(0.2);
    const auth = rng.pick(["authWpa2", "authWpa3", "authWpa2Wpa3"]);
    return {
      ipv4: ["192.168.1.1/24", "192.168.2.1/24", "10.0.0.1/16", "192.168.3.1/24"][index],
      domain: index === 0 ? "lan" : `lan${rng.chance(0.8) ? index : index + 3}`,
      ...rng.maybe(0.8, "vlan", index * 100),
      ...(index > 0 ? rng.maybe(0.3, rng.pick(["guest", "disableWhenOffline"]), true) : {}),
      dhcpv4Start: 20,
      basicServiceSets: ["RF_2GHZ", "RF_5GHZ"].map((band) => ({
        bssid: "aa:bb:cc:00:00:01", band, ifaceName: "wlan0",
        ssid: band === "RF_2GHZ" ? split : ssid,
        ...(hidden ? { hidden: true } : {}),
        [auth]: { password: DOTS, pmf: true },
      })),
    };
  });
}

function networks(c: Collector): void {
  c.hand("routerNetworks.isSubnetPreset", ["192.168.1.1/24"], ["10.3.0.1/16"], ["10.4.0.1/16"], ["192.168.1.1"], [""]);
  c.hand("routerNetworks.routerAddressForSubnet", ["192.168.1.1/24"], ["10.3.0.1"], [""]);
  c.hand("routerNetworks.ssidRefusal", ...["", "  ", " a ", "x".repeat(32), "x".repeat(33), "é".repeat(16), "é".repeat(17), ` ${"x".repeat(32)} `, "😀".repeat(8), "😀".repeat(9)].map((ssid) => [ssid]));
  c.hand("routerNetworks.splitSsidRefusal", ["Home", null], ["Home", "Home"], ["Home", " Home "], ["Home", "home"], ["Home", ""], ["Home", "x".repeat(33)]);
  const passwords = ["", "1234567", "12345678", "x".repeat(63), "x".repeat(64), "pass word~!", "pässword1", "pass\tword", DOTS, `abcdefg•`, "😀😀😀😀", "😀😀😀", "é".repeat(8)];
  c.hand("routerNetworks.newPasswordRefusal", ...passwords.map((text) => [text]));
  c.hand("routerNetworks.currentPasswordRefusal", ...passwords.map((text) => [text]));

  c.hand("routerNetworks.summarizeNetworks", [undefined], [[]]);
  c.random("routerNetworks.summarizeNetworks", 150, (rng) => [networkList(rng)]);
  const domain = (rng: Rng) => rng.pick([null, "lan", "lan1", "lan2", "none"]);
  c.random("routerNetworks.modeChangeAllowed", 80, (rng) => [rng.chance(0.05) ? undefined : networkList(rng), domain(rng)]);
  c.random("routerNetworks.subnetsAvailableTo", 60, (rng) => [rng.chance(0.05) ? undefined : networkList(rng), domain(rng)]);
  c.random("routerNetworks.passwordsNeeded", 100, (rng) => {
    const held = networkList(rng);
    return [rng.chance(0.05) ? undefined : held, change(rng, held)];
  });

  const good = { kind: "networks", change: { action: "add", ssid: "New", splitSsid: null, hidden: false, mode: "default", password: "correct horse" }, currentPasswords: [] };
  c.hand(
    "routerNetworks.networksUpdateRefusal",
    [good],
    // It guards against requests that are not shaped like one at all.
    [{ ...good, currentPasswords: null }], [{ ...good, currentPasswords: [null] }], [{ ...good, currentPasswords: [{ domain: "lan", ssid: "a" }] }],
    [{ kind: "networks", currentPasswords: [] }], [{ ...good, change: { action: "rename" } }], [{ ...good, change: { action: "remove" } }], [{ ...good, change: { ...good.change, password: 5 } }],
    [{ ...good, change: { ...good.change, splitSsid: undefined } }], [{ ...good, change: { ...good.change, hidden: null } }], [{ ...good, change: { ...good.change, action: "edit" } }],
    [{ ...good, change: { ...good.change, action: "edit", domain: "lan", subnet: 5 } }], [{ ...good, change: { ...good.change, action: "edit", domain: "lan", subnet: "10.9.0.1/16" } }],
  );
  c.random("routerNetworks.networksUpdateRefusal", 150, (rng) => [networksUpdate(c, rng, networkList(rng))]);
  c.random("routerNetworks.buildNetworksWrite", 350, (rng) => {
    const held = rng.chance(0.75) ? tidyNetworks(rng) : networkList(rng);
    return [held, networksUpdate(c, rng, held)];
  });
  c.random("routerNetworks.networkChangeVisible", 150, (rng) => {
    const held = tidyNetworks(rng);
    const target = rng.pick(c.oracle.call("routerNetworks.summarizeNetworks", held) as Json[]);
    const asked: Json = rng.chance(0.2)
      ? { action: "remove", domain: rng.pick([target.domain, "lan9"]) }
      : {
          action: rng.pick(["add", "edit"]), domain: target.domain, password: "correct horse",
          ssid: ` ${target.ssid as string}`, splitSsid: target.splitSsid, hidden: target.hidden, mode: target.mode,
          ...rng.maybe(0.3, "subnet", target.subnet),
          ...(rng.chance(0.5) ? rng.pick<Json>([{ ssid: "Else" }, { splitSsid: "Else" }, { hidden: !target.hidden }, { mode: "guest" }, { subnet: "10.3.0.1/16" }]) : {}),
        };
    return [asked, rng.chance(0.05) ? undefined : held];
  });
}

// ── Router writes ──────────────────────────────────────────────────────────

function routerWrites(c: Collector): void {
  const servers = (rng: Rng) => rng.list(0, 5, () => rng.pick(["1.1.1.1", " 1.1.1.1", "8.8.8.8", "2606:4700::1111", "2606:4700::1111".toUpperCase(), "9.9.9.9", "nope", ""]));
  c.hand("routerConfigUpdate.normalizeNameservers", [[]], [["1.1.1.1", "1.1.1.1"]], [["1.1.1.1", "8.8.8.8", "9.9.9.9", "1.0.0.1"]], [["1.1.1.1", "1.1.1.1", "1.1.1.1", "1.1.1.1", "1.1.1.1"]]);
  c.random("routerConfigUpdate.normalizeNameservers", 80, (rng) => [servers(rng)]);
  c.hand("routerConfigUpdate.meshNameRefusal", [""], [" \t"], ["Attic"]);
  const mesh = (rng: Rng) => Object.fromEntries(rng.some(["Router-1", "Router-2", "Router-3"], 0.7).map((id) => [id, { displayName: id, auth: "MESH_AUTH_TRUSTED", ...rng.maybe(0.7, "incarnation", "123") }]));
  const node = (rng: Rng) => rng.pick(["Router-1", "Router-2", "Router-9"]);
  c.random("routerConfigUpdate.buildMeshConfigs", 60, (rng) => [mesh(rng), node(rng), " Attic "]);
  c.hand("routerConfigUpdate.buildRouterConfigRequest", ["ut123", { kind: "factoryReset" }, undefined], ["Router-1", { kind: "meshName", deviceId: "Router-1", displayName: "x" }, undefined], ["Router-1", { kind: "networks", change: { action: "remove", domain: "lan" }, currentPasswords: [] }, {}]);
  c.random("routerConfigUpdate.buildRouterConfigRequest", 200, (rng) => {
    const target = rng.chance(0.95) ? "Router-1" : "router-1";
    const held = tidyNetworks(rng);
    return rng.pick<() => unknown[]>([
      () => [target, { kind: "customDns", nameservers: servers(rng) }, {}],
      () => [target, networksUpdate(c, rng, held), { networks: held }],
      () => [target, { kind: "factoryReset" }, {}],
      () => [target, { kind: "bypass", enabled: rng.chance(0.5) }, {}],
      () => [target, { kind: "meshName", deviceId: node(rng), displayName: rng.pick([" Attic ", " "]) }, { meshConfigs: mesh(rng) }],
    ])();
  });

  const config = (rng: Rng): Json => rng.maybe(0.9, "clientConfigs", rng.some([1, 2, 3], 0.7).map((clientId) => ({
    clientId,
    macAddress: "aa:bb:cc:dd:ee:ff",
    ...rng.maybe(0.5, "givenName", "Tablet"),
    ...rng.maybe(0.5, "weeklyBlockSchedules", rng.some([
      { blockRanges: [{ startMinutes: 60, endMinutes: 120 }], groupId: "bedtime" },
      { blockRanges: [{ startMinutes: 0, endMinutes: 10_080 }], groupId: "_permanent" },
      { blockRanges: [] },
    ])),
    ...rng.maybe(0.2, "groupId", "g"),
  })));
  const live = (rng: Rng) => rng.pick([undefined, {}, { clientId: 1, macAddress: "aa" }, { clientId: 2 }, { clientId: 2, macAddress: "" }, { clientId: 3, macAddress: "bb" }]);
  c.random("routerClientUpdate.buildRouterPauseRequest", 120, (rng) => [rng.chance(0.95) ? "Router-1" : "ut1", config(rng), rng.int(1, 3), rng.chance(0.5), live(rng)]);
  c.random("routerClientUpdate.buildRouterRenameRequest", 100, (rng) => [rng.chance(0.95) ? "Router-1" : "ut1", config(rng), rng.int(1, 3), rng.pick(["TV", ""]), live(rng)]);
  c.random("routerClientUpdate.clientIsHost", 150, (rng) => [
    {
      ...rng.maybe(0.7, "clientId", rng.int(0, 2)),
      ...rng.maybe(0.6, "macAddress", rng.pick(["AA:BB:CC:DD:EE:FF", "11:22:33:44:55:66", "11:22:33:44:55:aa", ""])),
      ...rng.maybe(0.6, "ipAddress", rng.pick(["192.168.1.5", "::ffff:192.168.1.5", "192.168.1.9", ""])),
      ...rng.maybe(0.5, "ipv6Addresses", rng.some(["FD00::5", "fd00::6"])),
    },
    {
      macAddresses: rng.some(["aa:bb:cc:dd:ee:ff", "11:22:33:44:55:AA"], 0.3),
      ipAddresses: rng.some(["192.168.1.5", "::FFFF:192.168.1.9", "fd00::5"], 0.3),
      ...rng.maybe(0.5, "clientId", rng.int(0, 2)),
    },
  ]);
}
