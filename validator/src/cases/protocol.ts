// The wire: gRPC-web framing, the protobuf codec, and DishClient over real HTTP.

import { Rng } from "../rng.ts";
import type { Schema } from "../schema.ts";
import { unknownFields } from "../schema.ts";
import { SCENARIOS, SLOW_SCENARIOS, type Replies } from "../fakeDevice.ts";
import { FORBIDDEN_FIELD, LIVE_METHODS } from "../ops.ts";
import type { Collector } from "./common.ts";

type Json = Record<string, unknown>;

export interface Fixtures {
  status: Json;
  history: Json;
  obstruction: Json;
}

const concat = (...parts: Uint8Array[]): Uint8Array => new Uint8Array(Buffer.concat(parts));
const text = (value: string): Uint8Array => new Uint8Array(Buffer.from(value));

export function frame(flag: number, payload: Uint8Array, claimed = payload.length): Uint8Array {
  const head = Buffer.alloc(5);
  head[0] = flag;
  head.writeUInt32BE(claimed, 1);
  return concat(head, payload);
}

export function framingCases(c: Collector): void {
  const op = "grpcWeb.decodeReply";
  const message = Uint8Array.from([8, 1, 18, 2, 104, 105]);
  const good = frame(0, message);
  const trailer = (value: string) => frame(0x80, text(value));
  const ok = trailer("grpc-status: 0\r\n");
  const reply = (body: Uint8Array, status = 200, headers: Record<string, string> = {}) => c.add("hand", op, { status, headers, body });
  const none = new Uint8Array();

  reply(concat(good, ok));
  reply(good);
  reply(ok);
  reply(none);
  reply(concat(frame(0, none), ok));
  reply(frame(0, none));
  // The status in the headers: with and without a body, whatever the case.
  for (const status of ["0", "00", "", " 0 ", "5", "16", "abc", "-1", "2.5"]) {
    reply(concat(good, ok), 200, { "grpc-status": status });
    reply(none, 200, { "grpc-status": status, "grpc-message": "from the header" });
  }
  reply(none, 200, { "Grpc-Status": "7", "Grpc-Message": "permission denied" });
  reply(none, 503, { "grpc-status": "14" });
  reply(concat(good, ok), 500, { "grpc-status": "0" });
  for (const status of [201, 299, 301, 400, 401, 403, 404, 418, 500, 502, 503, 504]) reply(concat(good, ok), status);
  for (const status of [200, 404]) reply(text("<html><body>Sign in</body></html>"), status, { "content-type": "text/html" });

  // Trailers, in the shapes servers write them.
  for (const value of [
    "grpc-status:0", "grpc-status: 0", "GRPC-STATUS: 0\r\n", "GRPC-STATUS: 5\r\nGrpc-Message: shouted", "grpc-status: 5\r\ngrpc-message: not%20found\r\n", "grpc-message: first\r\ngrpc-status: 3",
    "grpc-status: 3\r\ngrpc-status: 0", "grpc-status: 0\r\ngrpc-status: 9", "grpc-status: 3\ngrpc-message: x", "grpc-status:\r\n", "grpc-status: nope",
    "no colon here", "grpc-message: only", "", "\r\n\r\n", ": 4", "x-other: 1\r\ngrpc-status: 4", "grpc-status : 4", " grpc-status: 4", "grpc-message: a: b\r\ngrpc-status: 4",
    // A bare "%" is not valid percent-encoding, and the original's decoder throws on it.
    "grpc-status: 13\r\ngrpc-message: 100% broken", "grpc-status: 0\r\ngrpc-message: 100% fine", "grpc-message: 100%\r\ngrpc-status: 7", "grpc-message: %zz\r\ngrpc-status: 0",
    "grpc-message: %E0%A4%A", "grpc-message: %C3%28\r\ngrpc-status: 4", "grpc-message: %ff\r\ngrpc-status: 4\r\ngrpc-message: fine",
  ]) {
    reply(concat(good, trailer(value)));
    reply(trailer(value));
  }
  reply(concat(good, frame(0x81, text("grpc-status: 5"))));
  reply(concat(good, frame(0xff, text("grpc-status: 5"))));
  reply(concat(frame(0x01, text("skipped")), good, ok));
  reply(frame(0x01, message));
  reply(concat(frame(0, text("first")), good, ok));
  reply(concat(ok, good));
  reply(concat(trailer("grpc-status: 5"), good));

  // Cut short, or lying about its length.
  for (let length = 1; length < good.length; length++) reply(good.slice(0, length));
  for (const claimed of [0, 1, 5, 7, 100, 0x7fffffff, 0xffffffff]) {
    reply(frame(0, message, claimed));
    reply(concat(frame(0, message, claimed), ok));
  }
  // The whole order of events: what was said before a frame that is cut short.
  const short = frame(0, message, 7);
  const broken = trailer("grpc-status: 0\r\ngrpc-message: 100%");
  for (const before of [none, good, ok, trailer("grpc-status: 5"), trailer("x: y"), broken, trailer("grpc-status: 5\r\ngrpc-message: 5%")]) reply(concat(before, short));
  reply(short, 200, { "grpc-status": "0" });
  reply(short, 200, { "grpc-status": "4" });
  reply(short, 404);
  for (const flag of [1, 2, 0x7f, 0x80, 0x81]) reply(concat(good, frame(flag, text("grpc-status: 5"), 60)));
  reply(concat(good, frame(0, none, 1)));
  reply(concat(good, ok.slice(0, 4)));
  reply(concat(good, ok.slice(0, 12)));
  reply(concat(good, Uint8Array.from([0, 0])));
  reply(concat(good, trailer("grpc-status: 5").slice(0, 18)));

  c.random(op, 300, (rng) => {
    const parts = rng.list(0, 4, () => {
      const payload = rng.chance(0.4)
        ? text(rng.pick(["grpc-status: 0", "grpc-status: 7\r\ngrpc-message: no", "grpc-status:12", "x: y", "grpc-message: 5% off\r\ngrpc-status: 0", "grpc-status: 3\r\ngrpc-message: %"]))
        : Uint8Array.from(rng.list(0, 20, () => rng.int(0, 255)));
      const flag = rng.pick([0, 0, 0x80, 0x80, 1, 2, 0x7f, 0x81]);
      return frame(flag, payload, rng.chance(0.1) ? rng.int(0, 40) : payload.length);
    });
    let body = concat(...parts);
    if (rng.chance(0.15)) body = body.slice(0, rng.int(0, body.length));
    return [{ status: rng.chance(0.9) ? 200 : rng.pick([401, 404, 500]), headers: rng.maybe(0.1, "grpc-status", rng.pick(["0", "3"])), body }];
  });
}

/** Replies as DishClient's calls get them, from the recorded fixtures where there
 *  is one and in the same style where there is not. */
export function realisticReplies(fixtures: Fixtures): Record<string, Json> {
  const { deviceInfo, deviceState } = fixtures.status.dishGetStatus as Json;
  const clients = [
    { name: "phone", givenName: "Phone", macAddress: "60:74:f4:XX:XX:XX", ipAddress: "192.168.1.20", ipv6Addresses: ["fd00::20"], signalStrength: -51.5, iface: "RF_5GHZ", channelWidth: 80, clientId: 2882343476, associatedTimeS: 512, rxStatsValid: true, rxStats: { bytes: "123456789012", rateMbps: 866, throughputMbpsLast15sAvg: 1.25 }, txStats: { bytes: "99", throughputMbpsLast15sAvg: "NaN" } },
    { macAddress: "aa:bb:cc:XX:XX:XX", role: "REPEATER", deviceId: "Router-0100", clientId: 7, blocked: true },
    {},
  ];
  return {
    reboot: { reboot: {} },
    factoryReset: { factoryReset: {} },
    dishFactoryReset: { dishFactoryReset: {} },
    dishStow: { dishStow: {} },
    dishClearObstructionMap: { dishClearObstructionMap: {} },
    "dish:getStatus": fixtures.status,
    "router:getStatus": { apiVersion: "42", wifiGetStatus: { deviceInfo: { id: "Router-0100", hardwareVersion: "v4" }, deviceState, alerts: { thermalThrottle: true }, pingLatencyMs: 21.5, popPingLatencyMs: 24.75, popPingDropRate5m: 0.0125, dishPingLatencyMs: 1.5, ipv4WanAddress: "100.64.1.2" } },
    "dish:getHistory": fixtures.history,
    "router:getHistory": { apiVersion: "42", wifiGetHistory: { eventLog: { events: [{ severity: "EVENT_SEVERITY_WARNING", reason: "EVENT_REASON_ROUTER_POWER_CYCLE", startTimestampNs: "1783680000123456789", durationNs: "5000000000" }] } } },
    getDeviceInfo: { getDeviceInfo: { deviceInfo } },
    dishGetObstructionMap: fixtures.obstruction,
    getLocation: { getLocation: { lla: { lat: 6.5243793, lon: 3.3792057, alt: 41.25 }, source: "GPS" } },
    wifiGetClients: { wifiGetClients: { clients } },
    getRadioStats: { getRadioStats: { radioStats: [{ band: "RF_5GHZ", thermalStatus: { temp2: 61.5, dutyCycle: 100 } }, {}] } },
    dishGetConfig: { dishGetConfig: { dishConfig: { snowMeltMode: "ALWAYS_OFF", powerSaveStartMinutes: 120, applySnowMeltMode: true, swupdateRebootHour: 3 } } },
    getDiagnostics: { dishGetDiagnostics: { id: "ut01", hardwareVersion: "rev4", alerts: {} } },
    wifiGetConfig: { wifiGetConfig: { wifiConfig: { countryCode: "NG", nameservers: ["1.1.1.1"], networks: [{ ipv4: "192.168.1.1/24", domain: "lan", basicServiceSets: [{ ssid: "Café", band: "RF_2GHZ", authWpa2: { password: "••••••••" } }] }], meshConfigs: { "Router-0200": { displayName: "Attic", auth: "MESH_AUTH_TRUSTED", incarnation: "77" } }, clientConfigs: [{ clientId: 7, givenName: "Tablet" }] } } },
  };
}

/** The answer in each reply, for the random variants the fake device also serves. */
const ANSWERS: Record<string, string> = {
  "dish:getStatus": "dishGetStatus",
  "router:getStatus": "wifiGetStatus",
  "dish:getHistory": "dishGetHistory",
  "router:getHistory": "wifiGetHistory",
  getDiagnostics: "dishGetDiagnostics",
};

export function fakeReplies(schema: Schema, fixtures: Fixtures, seed: string): Replies {
  const realistic = realisticReplies(fixtures);
  const held = new Map<string, Uint8Array | null>();
  return (field, target, variant) => {
    const id = `${field}/${target}/${variant}`;
    let answer = held.get(id);
    if (answer === undefined) {
      const name = schema.request.fields.find((candidate) => candidate.number === field)?.jsonName ?? "";
      const key = `${target}:${name}` in realistic ? `${target}:${name}` : name;
      if (!(key in realistic)) answer = null;
      else if (variant === 0) answer = schema.encode(schema.response, realistic[key]);
      else answer = schema.encode(schema.response, schema.randomFor(schema.response, ANSWERS[key] ?? name, new Rng(`${seed}/reply/${id}`)));
      held.set(id, answer);
    }
    return answer;
  };
}

export function codecCases(c: Collector, schema: Schema, fixtures: Fixtures): void {
  const { request, response } = schema;
  const decode = "device.decodeResponse";
  const realistic = Object.values(realisticReplies(fixtures));
  for (const json of realistic) c.add("fixture", decode, schema.encode(response, json));

  const status = schema.encode(response, fixtures.status);
  const plain = (...bytes: number[]) => Uint8Array.from(bytes);
  c.hand(
    decode,
    [new Uint8Array()],
    [concat(status, unknownFields())],
    [concat(status, status)], // the same message twice merges into one
    [concat(schema.encode(response, { reboot: {} }), status)], // the last of a oneof wins
    [concat(status, schema.encode(response, { reboot: {} }))],
    [concat(status, schema.encode(response, { dishGetStatus: { popPingLatencyMs: 3 } }))],
    [status.slice(0, status.length - 1)],
    [plain(0xff, 0xff, 0xff)],
    [plain(0x1a, 0x05, 0x34)], // a string longer than what is left
    [plain(0x00, 0x01)], // field number zero
    [plain(0x18, 0x01)], // apiVersion as a varint? field 3 is a uint64
    [plain(0x10)],
  );
  // One message of every kind the device can send, then a random mix.
  for (const field of response.fields)
    c.random(decode, 1, () => {
      const rng = new Rng(`${field.jsonName}/decode`);
      return [schema.encode(response, schema.randomFor(response, field.jsonName, rng))];
    });
  c.random(decode, 500, (rng) => {
    let body = schema.encode(response, schema.randomJson(response, rng));
    if (rng.chance(0.15)) body = concat(body, unknownFields());
    if (rng.chance(0.1)) body = concat(body, schema.encode(response, schema.randomJson(response, rng)));
    if (rng.chance(0.12)) body = body.slice(0, rng.int(0, body.length));
    return [body];
  });

  const encode = "device.encodeRequest";
  c.hand(
    encode,
    [{}],
    [{ targetId: "Router-1", wifiGetConfig: {} }],
    [{ targetId: "Router-1", wifiGetClients: {} }],
    [{ targetId: "Router-1", factoryReset: {} }],
    [{ targetId: "ut01", dishSetConfig: { dishConfig: { snowMeltMode: "ALWAYS_ON", applySnowMeltMode: true, powerSaveMode: false, applyPowerSaveMode: true } } }],
    [{ targetId: "Router-1", wifiSetConfig: { wifiConfig: { nameservers: ["1.1.1.1"], applyNameservers: true } } }],
    [{ targetId: "Router-1", wifiSetConfig: { wifiConfig: { nameservers: [], applyNameservers: true } } }],
    [{ targetId: "Router-1", wifiSetConfig: { wifiConfig: { bypassMode: true, applyBypassMode: true } } }],
    [{ targetId: "Router-1", wifiSetConfig: { wifiConfig: { clientConfigs: [{ clientId: 2882343476, givenName: "Kid's 📱", weeklyBlockSchedules: [{ blockRanges: [{ startMinutes: 0, endMinutes: 10080 }], groupId: "_permanent" }] }], applyClientConfigs: true } } }],
    [{ targetId: "Router-1", wifiSetConfig: { wifiConfig: { networks: [{ ipv4: "192.168.1.1/24", domain: "lan", basicServiceSets: [{ ssid: "Home", band: "RF_5GHZ", authWpa2: { password: "correct horse" } }] }], applyNetworks: true } } }],
    [{ targetId: "Router-1", wifiSetConfig: { wifiConfig: { meshConfigs: { "Router-2": { displayName: "Attic", auth: "MESH_AUTH_TRUSTED" } }, applyMeshConfigs: true } } }],
    [{ dishStow: { unstow: true } }],
    // Map entries whose key, value or both are the default.
    [{ wifiSetConfig: { wifiConfig: { boot: { countByReasonDelta: { "0": 0, "-1": 0, "5": 0, "7": -1, "2147483647": 1 } } } } }],
    [{ wifiSetConfig: { wifiConfig: { meshConfigs: { "": {}, "Router-2": {} } } } }],
    // Refused by proto3 JSON.
    [{ noSuchField: 1 }],
    [{ dishStow: { unstow: "yes" } }],
    [{ dishStow: {}, reboot: {} }],
    [{ targetId: 5 }],
    [{ dishSetConfig: { dishConfig: { snowMeltMode: "SOMETIMES" } } }],
    [{ id: "not a number" }],
  );
  for (const field of request.fields.filter((candidate) => candidate.number !== FORBIDDEN_FIELD))
    c.random(encode, 1, () => [schema.randomFor(request, field.jsonName, new Rng(`${field.jsonName}/encode`))]);
  c.random(encode, 400, (rng) => [schema.randomJson(request, rng)]);
}

export interface LiveCase {
  op: string;
  target: "dish" | "router";
  /** A behaviour from fakeDevice.ts, or "closed" for a port nobody listens on. */
  scenario: string;
  rest: unknown[];
  /** Whether nothing at all may be sent. */
  silent?: boolean;
}

export function liveCases(seed: string, scale: number): LiveCase[] {
  const rng = new Rng(`${seed}/live`);
  const cases: LiveCase[] = [];
  const targets = ["dish", "router"] as const;
  for (const method of LIVE_METHODS) {
    const op = `live.${method}`;
    const argLists = method === "stow" ? [[true], [false]] : [[]];
    for (const rest of argLists) {
      for (const target of targets)
        for (const scenario of [...Object.keys(SCENARIOS).filter((name) => !SLOW_SCENARIOS.has(name)), "closed"])
          cases.push({ op, target, scenario: `${scenario}~0`, rest });
      for (let variant = 1; variant <= Math.max(1, Math.round(6 * scale)); variant++)
        cases.push({ op, target: rng.pick(targets), scenario: `${rng.pick(["normal", "one-chunk", "split-everywhere", "truncated-message"])}~${variant}`, rest });
    }
  }
  for (const [op, target] of [["live.getStatus", "dish"], ["live.getRouterStatus", "router"], ["live.getWifiClients", "router"]] as const)
    for (const scenario of SLOW_SCENARIOS) cases.push({ op, target, scenario: `${scenario}~0`, rest: [] });
  for (const target of targets) cases.push({ op: "live.rawField", target, scenario: "normal~0", rest: [FORBIDDEN_FIELD], silent: true });
  return cases;
}

