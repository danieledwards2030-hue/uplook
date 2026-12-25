#!/usr/bin/env python3
"""Local fake Starlink account + gRPC-web server for testing Uplook safely.

Binds strictly to 127.0.0.1, uses Python 3 stdlib only, contains zero real IDs or
sessions, and refuses field 1009 (get_ping).
"""

import argparse
import http.server
import json
import os
import struct
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "assets" / "fixtures"
SAMPLE_HISTORY = json.loads((FIXTURES / "sample-history.json").read_text())[
    "dishGetHistory"
]
SAMPLE_MAP = json.loads((FIXTURES / "sample-obstruction.json").read_text())[
    "dishGetObstructionMap"
]

DISH_ID = "ut-fake-001"
DISH_ID_2 = "ut-fake-002"
ROUTER_ID = "Router-fake-001"
ROUTER_ID_2 = "Router-fake-002"

SCENARIOS = (
    "normal",
    "two-dishes",
    "dish-quiet",
    "dish-off-quiet-return",
    "bypass-mode",
    "expired-login",
    "expired-after-data",
    "speedtest-already-running",
    "speedtest-stale-result",
    "speedtest-no-id",
    "speedtest-flaky-status",
    "router-alerts",
    "dish-offline",
    "no-internet",
    "outage",
    "clients-in-status-only",
    "bars-tall",
    "bars-zero",
    "bars-single",
)


# --- Minimal pure-Python protobuf codec ---
def varint(n: int) -> bytes:
    n = int(n)
    if n < 0:
        n &= (1 << 64) - 1
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)


def f_varint(field: int, val: int) -> bytes:
    return varint((field << 3) | 0) + varint(val)


def f_bool(field: int, val: bool) -> bytes:
    return f_varint(field, 1 if val else 0) if val else b""


def f_bytes(field: int, data: bytes) -> bytes:
    return varint((field << 3) | 2) + varint(len(data)) + data


def f_str(field: int, s: str) -> bytes:
    return f_bytes(field, s.encode("utf-8"))


def f_float(field: int, val: float) -> bytes:
    return varint((field << 3) | 5) + struct.pack("<f", float(val))


def f_packed_floats(field: int, vals) -> bytes:
    raw = b"".join(struct.pack("<f", float(v)) for v in vals)
    return f_bytes(field, raw)


def read_varint(buf: bytes, pos: int):
    val, shift = 0, 0
    while True:
        b = buf[pos]
        pos += 1
        val |= (b & 0x7F) << shift
        if not (b & 0x80):
            return val, pos
        shift += 7


def parse_request(msg: bytes):
    """Returns (target_id, op_field, has_get_ping_1009)."""
    pos, n = 0, len(msg)
    target = ""
    op_field = None
    saw_1009 = False
    while pos < n:
        tag, pos = read_varint(msg, pos)
        field, wt = tag >> 3, tag & 7
        if field == 1009:
            saw_1009 = True
        if wt == 0:
            _, pos = read_varint(msg, pos)
        elif wt == 2:
            ln, pos = read_varint(msg, pos)
            val = msg[pos : pos + ln]
            pos += ln
            if field == 13:
                target = val.decode("utf-8", "ignore")
            elif field >= 1000:
                op_field = field
        elif wt == 5:
            pos += 4
        elif wt == 1:
            pos += 8
        else:
            break
    return target, op_field, saw_1009


def grpc_frame(payload: bytes, status: int = 0, message: str = "") -> bytes:
    frames = b""
    if status == 0:
        frames += b"\x00" + struct.pack(">I", len(payload)) + payload
    trailer = f"grpc-status: {status}\r\n"
    if message:
        trailer += f"grpc-message: {message}\r\n"
    tb = trailer.encode("utf-8")
    frames += b"\x80" + struct.pack(">I", len(tb)) + tb
    return frames


def safe_floats(vals):
    out = []
    for v in vals:
        try:
            out.append(float(v))
        except (TypeError, ValueError):
            out.append(0.0)
    return out


# --- Protobuf message encoders (matching assets/dish.protoset) ---
def encode_dish_status(dish_id: str, router_id: str, scenario: str) -> bytes:
    now_ns = int(time.time() * 1e9)
    dev_info = (
        f_str(1, dish_id)
        + f_str(2, "rev4_fake_prod")
        + f_str(3, "2026.12.01.mr00001")
        + f_str(4, "US")
        + f_varint(8, 5)
    )
    dev_state = f_varint(1, 54321)
    if scenario == "router-alerts":
        alerts = f_bool(9, True)  # isHeating (Advisory)
        eth_speed = 1000
    elif scenario == "normal":
        alerts = (
            f_bool(2, True)  # thermalShutdown (Critical)
            + f_bool(18, True)  # slowEthernetSpeeds100 (Warning)
            + f_bool(17, True)  # lowerSignalThanPredicted (Warning)
            + f_bool(9, True)  # isHeating (Advisory)
        )
        eth_speed = 100
    else:
        alerts = f_bool(9, True)  # isHeating (Advisory)
        eth_speed = 1000

    obstruction = (
        f_float(1, 0.0085) + f_float(4, 15024.0) + f_varint(10, 4910)
    )
    role = 3 if scenario == "bypass-mode" else 1  # BYPASSED = 3, CONTROLLER = 1
    router_info = f_varint(1, role) + f_varint(2, now_ns)
    ds_entry = f_str(1, router_id) + f_bytes(2, router_info)
    status = (
        f_bytes(1, dev_info)
        + f_bytes(2, dev_state)
        + f_bytes(1005, alerts)
        + f_bytes(1004, obstruction)
        + f_varint(1016, eth_speed)
        + f_bool(1018, True)
        + f_float(1007, 148_500_000.0)
        + f_float(1008, 22_400_000.0)
        + f_float(1009, 24.5)
        + f_float(1011, -1.2)
        + f_float(1012, 76.5)
        + f_bytes(1050, ds_entry)
        + f_str(1040, router_id)
    )
    return f_bytes(2004, status)


def encode_outage(cause: int, start_ns: int, duration_ns: int) -> bytes:
    # DishOutage: 1=cause (enum), 2=start_timestamp_ns (int64), 3=duration_ns (uint64)
    return f_varint(1, cause) + f_varint(2, start_ns) + f_varint(3, duration_ns)


def encode_dish_history(scenario: str, history_polls: int, base_gps_ns: int) -> bytes:
    current = int(SAMPLE_HISTORY.get("current", 900)) + history_polls
    hist = (
        f_varint(1, current)
        + f_packed_floats(1001, safe_floats(SAMPLE_HISTORY["popPingDropRate"]))
        + f_packed_floats(1002, safe_floats(SAMPLE_HISTORY["popPingLatencyMs"]))
        + f_packed_floats(1003, safe_floats(SAMPLE_HISTORY["downlinkThroughputBps"]))
        + f_packed_floats(1004, safe_floats(SAMPLE_HISTORY["uplinkThroughputBps"]))
        + f_packed_floats(1010, safe_floats(SAMPLE_HISTORY["powerIn"]))
    )
    if scenario == "outage":
        # Historical outage keeps a constant start timestamp (should be baselined, not notified).
        old_start = base_gps_ns - 3_600 * 1_000_000_000
        hist += f_bytes(1009, encode_outage(5, old_start, 25 * 1_000_000_000))  # NO_SATS
        # Brand new outage appears starting from the 2nd history poll.
        if history_polls >= 2:
            new_start = base_gps_ns + 5 * 1_000_000_000
            hist += f_bytes(1009, encode_outage(5, new_start, 42 * 1_000_000_000))
    return f_bytes(2006, hist)


def encode_obstruction_map() -> bytes:
    snr = [float(x) for x in SAMPLE_MAP["snr"]]
    m = (
        f_varint(1, int(SAMPLE_MAP["numRows"]))
        + f_varint(2, int(SAMPLE_MAP["numCols"]))
        + f_packed_floats(3, snr)
        + f_float(4, float(SAMPLE_MAP.get("minElevationDeg", 25.0)))
        + f_float(5, float(SAMPLE_MAP.get("maxThetaDeg", 80.0)))
    )
    return f_bytes(2008, m)


def encode_speedtest_status(
    running: bool, test_id, down_mbps, up_mbps, down_err: int = 0, up_err: int = 0
) -> bytes:
    down = f_packed_floats(1, down_mbps) + (f_varint(2, down_err) if down_err else b"")
    up = f_packed_floats(1, up_mbps) + (f_varint(2, up_err) if up_err else b"")
    st = f_bool(1, running)
    if test_id is not None and test_id > 0:
        st += f_varint(2, test_id)
    st += f_bytes(1000, up) + f_bytes(1001, down)
    return f_bytes(1028, f_bytes(1, st))


def encode_wifi_client(name: str, mac: str, role: int, iface: int = 3) -> bytes:
    # WifiClient: 1=name, 2=mac_address, 3=ip_address, 4=signal_strength, 9=iface, 14=role
    # Interface: 1=ETH, 2=RF_2GHZ, 3=RF_5GHZ; Role: 1=CLIENT, 2=REPEATER, 3=CONTROLLER
    return (
        f_str(1, name)
        + f_str(2, mac)
        + f_str(3, "192.168.1.42")
        + f_float(4, -52.0)
        + f_varint(9, iface)
        + f_varint(14, role)
    )


def encode_wifi_status(router_id: str, scenario: str) -> bytes:
    # WifiGetStatusResponse: 3=device_info, 4=device_state, 1010=alerts, 3000=clients
    dev_info = (
        f_str(1, router_id)
        + f_str(2, "v3_fake_router")
        + f_str(3, "2026.12.01.mr00002")
        + f_str(4, "US")
    )
    dev_state = f_varint(1, 86400)
    alerts = b""
    if scenario == "router-alerts":
        # WifiAlerts: 1=thermal_throttle (Warning), 10=wan_eth_poor_connection (Warning),
        # 21=high_cable_ping_drop_rate (Warning, advice), 3=freshly_fused (Advisory)
        alerts = f_bool(1, True) + f_bool(10, True) + f_bool(21, True) + f_bool(3, True)
    st = f_bytes(3, dev_info) + f_bytes(4, dev_state) + f_bytes(1010, alerts)
    if scenario == "clients-in-status-only":
        st += f_bytes(3000, encode_wifi_client("Laptop-Fake", "AA:BB:CC:00:00:01", 1))
        st += f_bytes(3000, encode_wifi_client("Phone-Fake", "AA:BB:CC:00:00:02", 1))
    return f_bytes(3004, st)


def encode_wifi_clients(scenario: str) -> bytes:
    # WifiGetClientsResponse: 1=repeated clients (Role: 3=CONTROLLER, 1=CLIENT)
    if scenario == "clients-in-status-only":
        return f_bytes(
            3002, f_bytes(1, encode_wifi_client("MainRouter", "AA:BB:CC:00:00:FF", 3))
        )
    return f_bytes(
        3002,
        f_bytes(1, encode_wifi_client("MainRouter", "AA:BB:CC:00:00:FF", 3))
        + f_bytes(1, encode_wifi_client("Laptop-Fake", "AA:BB:CC:00:00:01", 1)),
    )


class State:
    def __init__(self, scenario: str):
        self.lock = threading.Lock()
        self.scenario = scenario
        self.base_gps_ns = int(time.time() * 1e9) - 315_964_800_000_000_000
        self.start_calls = 0
        self.speedtest_polls = 0
        self.speedtest_polls_after_start = 0
        self.get_ping_1009 = 0
        self.dish_status_calls = 0
        self.dish_history_calls = 0
        self.router_status_calls = 0
        self.router_clients_calls = 0
        self.test_id = 42
        self.started = False
        # Dynamic controls for multi-phase scenarios (127.0.0.1 only).
        self.dish_phase = "online"
        self.force_expired = False

    def is_dish_refusing(self) -> bool:
        if self.scenario in ("dish-offline", "dish-quiet"):
            return True
        if self.scenario == "dish-off-quiet-return":
            return self.dish_phase in ("offline", "quiet")
        return False

    def stats(self):
        with self.lock:
            return {
                "scenario": self.scenario,
                "dishPhase": self.dish_phase,
                "forceExpired": self.force_expired,
                "startSpeedtest": self.start_calls,
                "getSpeedtestStatus": self.speedtest_polls,
                "getPing1009": self.get_ping_1009,
                "dishStatus": self.dish_status_calls,
                "dishHistory": self.dish_history_calls,
                "routerStatus": self.router_status_calls,
                "routerClients": self.router_clients_calls,
            }


STATE: State = State("normal")


def make_handler(state: State):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            print(f"[fake-starlink:{state.scenario}] {fmt % args}", flush=True)

        def send_json(self, obj, extra_headers=None):
            body = json.dumps(obj).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            if extra_headers:
                for k, v in extra_headers:
                    self.send_header(k, v)
            self.end_headers()
            self.wfile.write(body)

        def drop_connection(self):
            # Simulate unreachable Starlink / no internet by closing without HTTP reply.
            try:
                self.connection.shutdown(2)
            except OSError:
                pass
            self.connection.close()

        def do_GET(self):
            if self.path == "/__stats":
                self.send_json(state.stats())
                return
            if state.scenario == "no-internet":
                print("[fake-starlink] dropping GET to simulate no-internet", flush=True)
                self.drop_connection()
                return
            if self.path.startswith("/__phase/"):
                phase = self.path.removeprefix("/__phase/").strip()
                if phase not in ("online", "offline", "quiet", "returned"):
                    self.send_response(400)
                    self.end_headers()
                    return
                with state.lock:
                    state.dish_phase = phase
                print(f"[fake-starlink:{state.scenario}] phase -> {phase}", flush=True)
                self.send_json({"ok": True, "dishPhase": phase})
                return
            if self.path == "/__expire":
                with state.lock:
                    state.force_expired = True
                print(f"[fake-starlink:{state.scenario}] login -> expired (401)", flush=True)
                self.send_json({"ok": True, "forceExpired": True})
                return
            if self.path.startswith("/auth-rp/auth/user"):
                if state.scenario == "expired-login" or state.force_expired:
                    self.send_response(401)
                    self.send_header("Content-Type", "application/json")
                    body = b'{"error":"unauthorized"}'
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                self.send_json(
                    {"ok": True},
                    [("Set-Cookie", "Starlink.Com.Access=fake-access; Path=/")],
                )
                return
            if self.path.startswith("/api/webagg/v2/accounts/service-lines"):
                self.send_json(
                    {
                        "content": {
                            "results": [
                                {
                                    "accountReferenceId": "ACC-FAKE-001",
                                    "serviceLineNumber": "SL-FAKE-001",
                                }
                            ]
                        }
                    }
                )
                return
            if self.path.startswith("/api/webagg/v2/accounts/service-line/"):
                self.send_json(
                    {
                        "content": {
                            "nickname": "Home",
                            "displayName": "Residential",
                            "subscription": {
                                "productDescription": "Residential",
                                "active": True,
                                "startDate": "2025-01-15T00:00:00Z",
                            },
                            "userTerminals": [
                                {
                                    "userTerminalId": DISH_ID.removeprefix("ut"),
                                    "nickname": "Home",
                                },
                                {
                                    "userTerminalId": DISH_ID_2.removeprefix("ut"),
                                    "nickname": "Travel",
                                },
                            ],
                        }
                    }
                )
                return
            if self.path.startswith("/api/telemetryagg/v1/data-usage/"):
                if state.scenario == "bars-zero":
                    cycles = [
                        {
                            "startDate": "2026-12-01",
                            "endDate": "2026-12-31",
                            "totalAmountGB": 0.0,
                            "dailyData": [[0.0] for _ in range(10)],
                        }
                    ]
                elif state.scenario == "bars-single":
                    cycles = [
                        {
                            "startDate": "2026-12-01",
                            "endDate": "2026-12-31",
                            "totalAmountGB": 42.5,
                            "dailyData": [[42.5]],
                        }
                    ]
                elif state.scenario == "bars-tall":
                    cycles = [
                        {
                            "startDate": "2026-12-11",
                            "endDate": "2027-01-11",
                            "totalAmountGB": 185.2,
                            "dailyData": [
                                [2.4],
                                [18.5],
                                [66.89],
                                [2.8],
                                [1.2],
                                [3.1],
                                [89.4],
                                [0.9],
                            ],
                        }
                    ]
                else:
                    cycles = [
                        {
                            "startDate": "2026-12-11",
                            "endDate": "2027-01-11",
                            "totalAmountGB": 185.2,
                            "dailyData": [
                                [2.4],
                                [18.5],
                                [66.89],
                                [2.8],
                                [1.2],
                                [3.1],
                                [4.0],
                                [5.5],
                            ],
                        }
                    ]
                self.send_json(
                    {
                        "content": {
                            "servicePlan": {
                                "displayName": "Residential",
                                "usageLimitGB": 100000.0,
                            },
                            "billingCyclesAnnotated": cycles,
                        }
                    }
                )
                return
            self.send_response(404)
            self.end_headers()

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length)
            if state.scenario == "no-internet":
                print("[fake-starlink] dropping POST to simulate no-internet", flush=True)
                self.drop_connection()
                return
            if state.force_expired and self.path.startswith("/api/"):
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
                body = b'{"error":"unauthorized"}'
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if self.path.startswith("/api/device-data/cache/v1/telemetry"):
                now_ns = int(time.time() * 1e9)
                quiet_ns = now_ns - int(2.5 * 3600 * 1e9)
                offline_ns = now_ns - int(120 * 1e9)
                if state.scenario == "dish-quiet":
                    rows = [["u", DISH_ID_2, str(quiet_ns), 0, 0.0]]
                elif state.scenario == "dish-off-quiet-return":
                    with state.lock:
                        phase = state.dish_phase
                    if phase == "offline":
                        rows = [["u", DISH_ID, str(offline_ns), 54321, 0.96]]
                    elif phase == "quiet":
                        rows = [["u", DISH_ID, str(quiet_ns), 0, 0.0]]
                    else:
                        rows = [["u", DISH_ID, str(now_ns), 54321, 0.96]]
                elif state.scenario == "two-dishes":
                    rows = [
                        ["u", DISH_ID, str(now_ns), 54321, 0.96],
                        ["u", DISH_ID_2, str(quiet_ns), 0, 0.0],
                    ]
                else:
                    rows = [["u", DISH_ID, str(now_ns), 54321, 0.96]]
                self.send_json(
                    {
                        "data": {
                            "columnNamesByDeviceType": {
                                "u": [
                                    "DeviceType",
                                    "DeviceId",
                                    "UtcTimestampNs",
                                    "Uptime",
                                    "SignalQuality",
                                ]
                            },
                            "values": rows,
                        }
                    }
                )
                return
            if self.path.startswith("/api/SpaceX.API.Device.Device/Handle"):
                msg = (
                    body[5 : 5 + struct.unpack(">I", body[1:5])[0]]
                    if len(body) >= 5
                    else b""
                )
                target, op, saw_1009 = parse_request(msg)
                if op == 1009 or saw_1009:
                    with state.lock:
                        state.get_ping_1009 += 1
                    print(
                        f"[fake-starlink] FORBIDDEN get_ping (field 1009) from {target}!",
                        file=sys.stderr,
                        flush=True,
                    )
                    framed = grpc_frame(b"", status=3, message="get_ping 1009 forbidden")
                    self.send_grpc(framed)
                    return

                router_id = ROUTER_ID_2 if target == DISH_ID_2 else ROUTER_ID
                framed = self.handle_op(state, target, router_id, op)
                self.send_grpc(framed)
                return
            self.send_response(404)
            self.end_headers()

        def handle_op(self, st: State, target: str, router_id: str, op):
            sc = st.scenario
            if op == 1004:  # getStatus
                if target.startswith("Router"):
                    with st.lock:
                        st.router_status_calls += 1
                    return grpc_frame(encode_wifi_status(target, sc))
                with st.lock:
                    st.dish_status_calls += 1
                    refusing = st.is_dish_refusing()
                if refusing:
                    print(f"[fake-starlink:{sc}] returning UNAVAILABLE for dish status", flush=True)
                    return grpc_frame(b"", status=14, message="dish unreachable")
                return grpc_frame(encode_dish_status(target, router_id, sc))
            if op == 1007:  # getHistory
                if target.startswith("Router"):
                    return grpc_frame(f_bytes(3006, b""))
                with st.lock:
                    st.dish_history_calls += 1
                    polls = st.dish_history_calls
                    refusing = st.is_dish_refusing()
                if refusing:
                    return grpc_frame(b"", status=14, message="dish unreachable")
                return grpc_frame(encode_dish_history(sc, polls, st.base_gps_ns))
            if op == 2008:  # dishGetObstructionMap
                return grpc_frame(encode_obstruction_map())
            if op == 3002:  # wifiGetClients
                with st.lock:
                    st.router_clients_calls += 1
                return grpc_frame(encode_wifi_clients(sc))
            if op == 1027:  # startSpeedtest
                with st.lock:
                    st.start_calls += 1
                    st.started = True
                    st.speedtest_polls_after_start = 0
                    st.test_id += 1
                    count = st.start_calls
                print(
                    f"[fake-starlink] startSpeedtest #{count} on {target} (scenario={sc})",
                    flush=True,
                )
                return grpc_frame(f_bytes(1027, b""))
            if op == 1028:  # getSpeedtestStatus
                with st.lock:
                    st.speedtest_polls += 1
                    n_total = st.speedtest_polls
                    if st.started:
                        st.speedtest_polls_after_start += 1
                    n_after = st.speedtest_polls_after_start
                    started = st.started
                    tid = st.test_id
                print(
                    f"[fake-starlink] getSpeedtestStatus total=#{n_total} after_start=#{n_after} (scenario={sc})",
                    flush=True,
                )
                return self.speedtest_reply(sc, started, n_total, n_after, tid)
            print(f"[fake-starlink] unhandled op={op} target={target}", flush=True)
            return grpc_frame(b"")

        def speedtest_reply(
            self, sc: str, started: bool, n_total: int, n_after: int, tid: int
        ) -> bytes:
            if sc == "speedtest-already-running":
                if n_total == 1:
                    return grpc_frame(
                        encode_speedtest_status(
                            True,
                            99,
                            [142.0, 168.5, 179.1],
                            [20.4, 24.1],
                        )
                    )
                if n_total == 2:
                    return grpc_frame(
                        encode_speedtest_status(
                            True,
                            99,
                            [142.0, 168.5, 179.1, 195.3, 204.7],
                            [20.4, 24.1, 26.8],
                        )
                    )
                return grpc_frame(
                    encode_speedtest_status(
                        False,
                        99,
                        [142.0, 168.5, 179.1, 195.3, 204.7, 211.2, 198.4],
                        [20.4, 24.1, 26.8, 28.0, 25.9],
                    )
                )

            if sc == "speedtest-stale-result":
                if not started or n_after <= 2:
                    # Stale previous run (id=10, running=false)
                    return grpc_frame(
                        encode_speedtest_status(
                            False,
                            10,
                            [42.0, 48.0, 45.0],
                            [6.5, 7.1],
                        )
                    )
                if n_after == 3:
                    return grpc_frame(
                        encode_speedtest_status(
                            True,
                            tid,
                            [170.2, 188.4, 202.1],
                            [22.0, 26.5],
                        )
                    )
                return grpc_frame(
                    encode_speedtest_status(
                        False,
                        tid,
                        [170.2, 188.4, 202.1, 214.0, 229.6],
                        [22.0, 26.5, 29.1, 27.8],
                    )
                )

            if sc == "speedtest-no-id":
                if not started or n_after == 1:
                    # Same stale samples with NO id field
                    return grpc_frame(
                        encode_speedtest_status(
                            False,
                            None,
                            [50.0, 52.0],
                            [8.0, 9.0],
                        )
                    )
                return grpc_frame(
                    encode_speedtest_status(
                        False,
                        None,
                        [181.5, 196.2, 210.8, 204.1],
                        [24.3, 27.9, 29.5],
                    )
                )

            if sc == "speedtest-flaky-status":
                if not started:
                    return grpc_frame(encode_speedtest_status(False, 5, [80.0], [12.0]))
                if n_after == 1:
                    return grpc_frame(
                        encode_speedtest_status(
                            True, tid, [130.0, 155.4, 171.2], [19.0, 21.5]
                        )
                    )
                if n_after in (2, 3):
                    print(
                        f"[fake-starlink] injecting transient UNAVAILABLE on poll #{n_after}",
                        flush=True,
                    )
                    return grpc_frame(
                        b"", status=14, message="temporary relay timeout"
                    )
                return grpc_frame(
                    encode_speedtest_status(
                        False,
                        tid,
                        [130.0, 155.4, 171.2, 189.0, 201.4, 218.2],
                        [19.0, 21.5, 24.8, 27.3],
                    )
                )

            # Default / normal
            if not started:
                return grpc_frame(encode_speedtest_status(False, 40, [95.0], [14.0]))
            if n_after == 1:
                return grpc_frame(
                    encode_speedtest_status(
                        True,
                        tid,
                        [118.4, 152.7, 178.2, 165.9, 194.1],
                        [18.2, 22.8, 24.5],
                    )
                )
            return grpc_frame(
                encode_speedtest_status(
                    False,
                    tid,
                    [118.4, 152.7, 178.2, 165.9, 194.1, 212.6, 189.3, 205.8, 197.4, 224.9],
                    [18.2, 22.8, 24.5, 21.7, 26.3, 28.9, 25.1, 27.4, 23.8, 31.2],
                )
            )

        def send_grpc(self, framed: bytes):
            self.send_response(200)
            self.send_header("Content-Type", "application/grpc-web+proto")
            self.send_header("Content-Length", str(len(framed)))
            self.end_headers()
            self.wfile.write(framed)

    return Handler


def main():
    parser = argparse.ArgumentParser(description="Fake Starlink server on 127.0.0.1")
    parser.add_argument("--port", type=int, default=0, help="Port on 127.0.0.1 (0=auto)")
    parser.add_argument("--scenario", choices=SCENARIOS, default="normal")
    args = parser.parse_args()

    state = State(args.scenario)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(state))
    actual_port = server.server_address[1]
    print(f"PORT={actual_port} SCENARIO={args.scenario}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        print(json.dumps(state.stats()), flush=True)
        if state.get_ping_1009 > 0:
            sys.exit(1)


if __name__ == "__main__":
    main()
