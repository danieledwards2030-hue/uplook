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
    "router-writes",
    "write-refused",
    "write-refused-paused",
    "write-no-effect",
    "write-list-changed",
    "write-dish-offline",
    "write-missing-list",
    "write-empty-list",
    "write-short-list",
    "write-lost-reply-applied",
    "write-lost-reply-no-readback",
    "write-lost-reply-status14",
    "write-corrupt-other",
    "write-host-twice",
    "write-expired-after-send",
    "write-two-dishes",
    "write-missing-unnamed",
    "write-empty-unnamed",
    "write-save-disconnected",
    "write-missing-disconnected",
    "write-http-504-applied",
    "write-http-504-not-applied",
    "write-unreadable-applied",
    "write-corrupt-other-no-effect",
    "write-mesh-drops-other",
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
    """Returns (target_id, op_field, op_payload, has_get_ping_1009)."""
    pos, n = 0, len(msg)
    target = ""
    op_field = None
    op_payload = b""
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
                op_payload = val
        elif wt == 5:
            pos += 4
        elif wt == 1:
            pos += 8
        else:
            break
    return target, op_field, op_payload, saw_1009


def iter_proto_fields(buf: bytes):
    pos, n = 0, len(buf)
    while pos < n:
        tag, pos = read_varint(buf, pos)
        field, wt = tag >> 3, tag & 7
        if wt == 0:
            val, pos = read_varint(buf, pos)
            yield field, wt, val
        elif wt == 2:
            ln, pos = read_varint(buf, pos)
            yield field, wt, buf[pos : pos + ln]
            pos += ln
        elif wt == 5:
            yield field, wt, buf[pos : pos + 4]
            pos += 4
        elif wt == 1:
            yield field, wt, buf[pos : pos + 8]
            pos += 8
        else:
            break


def decode_block_range(buf: bytes):
    start_m, end_m = 0, 0
    for f, wt, v in iter_proto_fields(buf):
        if f == 1 and wt == 0:
            start_m = int(v)
        elif f == 2 and wt == 0:
            end_m = int(v)
    return {"startMinutes": start_m, "endMinutes": end_m}


def decode_schedule(buf: bytes):
    ranges = []
    group_id = ""
    for f, wt, v in iter_proto_fields(buf):
        if f == 1 and wt == 2:
            ranges.append(decode_block_range(v))
        elif f == 2 and wt == 2:
            group_id = v.decode("utf-8", "ignore")
    return {"blockRanges": ranges, "groupId": group_id}


def decode_client_config(buf: bytes):
    cfg = {
        "clientId": 0,
        "macAddress": "",
        "givenName": "",
        "weeklyBlockSchedules": [],
        "groupId": "",
    }
    for f, wt, v in iter_proto_fields(buf):
        if f == 1 and wt == 0:
            cfg["clientId"] = int(v)
        elif f == 2 and wt == 2:
            cfg["macAddress"] = v.decode("utf-8", "ignore")
        elif f == 3 and wt == 2:
            cfg["givenName"] = v.decode("utf-8", "ignore")
        elif f == 5 and wt == 2:
            cfg["weeklyBlockSchedules"].append(decode_schedule(v))
        elif f == 6 and wt == 2:
            cfg["groupId"] = v.decode("utf-8", "ignore")
    return cfg


def decode_wifi_set_config(payload: bytes):
    """Returns (apply_client_configs, client_configs_list)."""
    apply_clients = False
    clients = []
    for f, wt, v in iter_proto_fields(payload):
        if f == 1 and wt == 2:  # wifi_config
            for cf, cwt, cv in iter_proto_fields(v):
                if cf == 1089 and cwt == 0:
                    apply_clients = bool(cv)
                elif cf == 74 and cwt == 2:
                    clients.append(decode_client_config(cv))
    return apply_clients, clients


def encode_block_range(r: dict) -> bytes:
    return f_varint(1, r.get("startMinutes", 0)) + f_varint(2, r.get("endMinutes", 0))


def encode_schedule(s: dict) -> bytes:
    out = b""
    for r in s.get("blockRanges", []):
        out += f_bytes(1, encode_block_range(r))
    if s.get("groupId"):
        out += f_str(2, s["groupId"])
    return out


def encode_client_config(c: dict) -> bytes:
    out = b""
    if c.get("clientId"):
        out += f_varint(1, c["clientId"])
    if c.get("macAddress"):
        out += f_str(2, c["macAddress"])
    if c.get("givenName"):
        out += f_str(3, c["givenName"])
    for s in c.get("weeklyBlockSchedules", []):
        out += f_bytes(5, encode_schedule(s))
    if c.get("groupId"):
        out += f_str(6, c["groupId"])
    return out


def encode_mesh_config(node: dict) -> bytes:
    out = b""
    if node.get("displayName"):
        out += f_str(1, node["displayName"])
    if node.get("auth"):
        out += f_varint(3, int(node["auth"]))
    if node.get("incarnation"):
        out += f_varint(7, int(node["incarnation"]))
    if node.get("hardwareVersion"):
        out += f_str(9, node["hardwareVersion"])
    return out


def decode_mesh_config(buf: bytes) -> dict:
    node = {"displayName": "", "auth": 0, "incarnation": 0, "hardwareVersion": ""}
    for f, wt, v in iter_proto_fields(buf):
        if f == 1 and wt == 2:
            node["displayName"] = v.decode("utf-8", "ignore")
        elif f == 3 and wt == 0:
            node["auth"] = int(v)
        elif f == 7 and wt == 0:
            node["incarnation"] = int(v)
        elif f == 9 and wt == 2:
            node["hardwareVersion"] = v.decode("utf-8", "ignore")
    return node


def decode_wifi_set_config_ext(payload: bytes):
    apply_clients = False
    clients = []
    apply_mesh = False
    mesh_configs = {}
    apply_ns = False
    nameservers = []
    for f, wt, v in iter_proto_fields(payload):
        if f == 1 and wt == 2:  # wifi_config
            for cf, cwt, cv in iter_proto_fields(v):
                if cf == 1089 and cwt == 0:
                    apply_clients = bool(cv)
                elif cf == 74 and cwt == 2:
                    clients.append(decode_client_config(cv))
                elif cf == 1033 and cwt == 0:
                    apply_mesh = bool(cv)
                elif cf == 33 and cwt == 2:
                    k, val = "", {}
                    for mf, mwt, mv in iter_proto_fields(cv):
                        if mf == 1 and mwt == 2:
                            k = mv.decode("utf-8", "ignore")
                        elif mf == 2 and mwt == 2:
                            val = decode_mesh_config(mv)
                    if k:
                        mesh_configs[k] = val
                elif cf == 1054 and cwt == 0:
                    apply_ns = bool(cv)
                elif cf == 30 and cwt == 2:
                    nameservers.append(cv.decode("utf-8", "ignore"))
    return apply_clients, clients, apply_mesh, mesh_configs, apply_ns, nameservers


def encode_wifi_config_response(
    client_configs, country_code: str = "US", mesh_configs=None, nameservers=None
) -> bytes:
    wc = b""
    if country_code:
        wc += f_str(3, country_code)
    if client_configs is not None:
        for c in client_configs:
            wc += f_bytes(74, encode_client_config(c))
    if mesh_configs is not None:
        for k, node in mesh_configs.items():
            entry = f_str(1, k) + f_bytes(2, encode_mesh_config(node))
            wc += f_bytes(33, entry)
    if nameservers is not None:
        for ns in nameservers:
            wc += f_str(30, ns)
    return f_bytes(3009, f_bytes(1, wc))


def encode_wifi_set_config_response(
    client_configs: list, country_code: str = "US", mesh_configs=None, nameservers=None
) -> bytes:
    wc = b""
    if country_code:
        wc += f_str(3, country_code)
    for c in client_configs:
        wc += f_bytes(74, encode_client_config(c))
    if mesh_configs is not None:
        for k, node in mesh_configs.items():
            entry = f_str(1, k) + f_bytes(2, encode_mesh_config(node))
            wc += f_bytes(33, entry)
    if nameservers is not None:
        for ns in nameservers:
            wc += f_str(30, ns)
    return f_bytes(3001, f_bytes(1, wc))


def default_dish_config() -> dict:
    return {
        "snowMeltMode": 0,  # 0=AUTO, 1=ALWAYS_ON, 2=ALWAYS_OFF
        "powerSaveStartMinutes": 0,  # 0 = midnight UTC (omitted on wire)
        "powerSaveDurationMinutes": 420,  # 7 hours
        "powerSaveMode": False,
        "swupdateThreeDayDeferralEnabled": False,
        "swupdateRebootHour": 3,
    }


def encode_dish_config(cfg: dict) -> bytes:
    """Encode DishConfig matching proto3 wire rules: omit 0 and False defaults."""
    out = b""
    if cfg.get("snowMeltMode", 0):
        out += f_varint(1, int(cfg["snowMeltMode"]))
    if cfg.get("powerSaveStartMinutes", 0):
        out += f_varint(4, int(cfg["powerSaveStartMinutes"]))
    if cfg.get("powerSaveDurationMinutes", 0):
        out += f_varint(5, int(cfg["powerSaveDurationMinutes"]))
    if cfg.get("powerSaveMode", False):
        out += f_bool(6, True)
    if cfg.get("swupdateThreeDayDeferralEnabled", False):
        out += f_bool(7, True)
    if cfg.get("swupdateRebootHour", 0):
        out += f_varint(9, int(cfg["swupdateRebootHour"]))
    return out


def encode_dish_get_config_response(cfg: dict) -> bytes:
    return f_bytes(2011, f_bytes(1, encode_dish_config(cfg)))


def encode_dish_set_config_response(cfg: dict) -> bytes:
    return f_bytes(2010, f_bytes(1, encode_dish_config(cfg)))


def decode_dish_set_config(payload: bytes) -> dict:
    """Decode DishSetConfigRequest preserving exact field presence on the wire."""
    sent = {}
    for f, wt, v in iter_proto_fields(payload):
        if f == 1 and wt == 2:  # dish_config
            for cf, cwt, cv in iter_proto_fields(v):
                if cwt != 0:
                    continue
                name = {
                    1: "snowMeltMode",
                    2: "locationRequestMode",
                    3: "levelDishMode",
                    4: "powerSaveStartMinutes",
                    5: "powerSaveDurationMinutes",
                    6: "powerSaveMode",
                    7: "swupdateThreeDayDeferralEnabled",
                    8: "assetClass",
                    9: "swupdateRebootHour",
                    1001: "applySnowMeltMode",
                    2001: "applyLocationRequestMode",
                    3001: "applyLevelDishMode",
                    4001: "applyPowerSaveStartMinutes",
                    5001: "applyPowerSaveDurationMinutes",
                    6001: "applyPowerSaveMode",
                    7001: "applySwupdateThreeDayDeferralEnabled",
                    8001: "applyAssetClass",
                    9001: "applySwupdateRebootHour",
                }.get(cf, f"field_{cf}")
                if name.startswith("apply") or name in (
                    "powerSaveMode",
                    "swupdateThreeDayDeferralEnabled",
                ):
                    sent[name] = bool(cv)
                else:
                    sent[name] = int(cv)
    return sent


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
def encode_dish_status(
    dish_id: str,
    router_id: str,
    scenario: str,
    has_actuators: int = 0,
    stow_requested: bool = False,
) -> bytes:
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
        + (f_bool(1010, True) if stow_requested else b"")
        + (f_varint(1023, has_actuators) if has_actuators else b"")
    )
    return f_bytes(2004, status)


def encode_outage(cause: int, start_ns: int, duration_ns: int) -> bytes:
    # DishOutage: 1=cause (enum), 2=start_timestamp_ns (int64), 3=duration_ns (uint64)
    return f_varint(1, cause) + f_varint(2, start_ns) + f_varint(3, duration_ns)


def encode_dish_history(scenario: str, history_polls: int, base_gps_ns: int, sleep_outages=None) -> bytes:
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
    if sleep_outages:
        for start_gps_ns, dur_ns in sleep_outages:
            hist += f_bytes(1009, encode_outage(11, start_gps_ns, dur_ns))  # SLEEPING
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


def encode_wifi_client(
    name: str,
    mac: str,
    role: int,
    iface: int = 3,
    client_id: int = 0,
    given_name: str = "",
    blocked: bool = False,
    ip: str = "192.168.1.42",
) -> bytes:
    # WifiClient: 1=name, 2=mac_address, 3=ip_address, 4=signal_strength, 9=iface,
    # 14=role, 31=given_name, 42=blocked, 43=client_id
    # Interface: 1=ETH, 2=RF_2GHZ, 3=RF_5GHZ; Role: 1=CLIENT, 2=REPEATER, 3=CONTROLLER
    out = (
        f_str(1, name)
        + f_str(2, mac)
        + f_str(3, ip)
        + f_float(4, -52.0)
        + f_varint(9, iface)
        + f_varint(14, role)
    )
    if given_name:
        out += f_str(31, given_name)
    if blocked:
        out += f_bool(42, True)
    if client_id:
        out += f_varint(43, client_id)
    return out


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


def is_permanently_blocked(cfg: dict) -> bool:
    return any(s.get("groupId") == "_permanent" for s in cfg.get("weeklyBlockSchedules", []))


def encode_wifi_clients(scenario: str, client_configs=None, hide_block_cids=None) -> bytes:
    # WifiGetClientsResponse: 1=repeated clients (Role: 3=CONTROLLER, 1=CLIENT)
    if scenario == "clients-in-status-only":
        return f_bytes(
            3002, f_bytes(1, encode_wifi_client("MainRouter", "AA:BB:CC:00:00:FF", 3))
        )
    if client_configs is not None:
        raw = f_bytes(1, encode_wifi_client("MainRouter", "AA:BB:CC:00:00:FF", 3))
        for cfg in client_configs:
            cid = cfg["clientId"]
            base_name = {
                101: "Laptop-Fake",
                102: "Lamp-Fake",
                103: "Tablet-Fake",
                104: "MacBook-Eth",
            }.get(cid, f"Device-{cid}")
            iface = 1 if cid == 104 else 3
            ip = "192.168.1.50" if cid in (101, 104) and scenario == "write-host-twice" else f"192.168.1.{40 + (cid % 50)}"
            reported_blocked = (
                False if (hide_block_cids and cid in hide_block_cids) else is_permanently_blocked(cfg)
            )
            raw += f_bytes(
                1,
                encode_wifi_client(
                    base_name,
                    cfg["macAddress"],
                    1,
                    iface=iface,
                    client_id=cid,
                    given_name=cfg.get("givenName", ""),
                    blocked=reported_blocked,
                    ip=ip,
                ),
            )
        return f_bytes(3002, raw)
    return f_bytes(
        3002,
        f_bytes(1, encode_wifi_client("MainRouter", "AA:BB:CC:00:00:FF", 3))
        + f_bytes(
            1,
            encode_wifi_client("Laptop-Fake", "AA:BB:CC:00:00:01", 1, client_id=101),
        ),
    )


_PROTOSET_CACHE = None


def load_protoset_messages():
    global _PROTOSET_CACHE
    if _PROTOSET_CACHE is not None:
        return _PROTOSET_CACHE
    msgs = {}

    def parse_msg(buf: bytes, prefix: str):
        name = ""
        fields = []
        nested = []
        is_map = False
        for f, wt, v in iter_proto_fields(buf):
            if f == 1 and wt == 2:
                name = v.decode("utf-8", "ignore")
            elif f == 2 and wt == 2:
                fn, num, label, ftype, tname, oneof = "", 0, 1, 0, "", None
                for ff, _fwt, fv in iter_proto_fields(v):
                    if ff == 1:
                        fn = fv.decode("utf-8", "ignore")
                    elif ff == 3:
                        num = int(fv)
                    elif ff == 4:
                        label = int(fv)
                    elif ff == 5:
                        ftype = int(fv)
                    elif ff == 6:
                        tname = fv.decode("utf-8", "ignore").lstrip(".")
                    elif ff == 9:
                        oneof = int(fv)
                fields.append((fn, num, label, ftype, tname, oneof))
            elif f == 3 and wt == 2:
                nested.append(v)
            elif f == 7 and wt == 2:
                for of, _owt, ov in iter_proto_fields(v):
                    if of == 7 and ov:
                        is_map = True
        full = f"{prefix}.{name}" if prefix else name
        msgs[full] = {"fields": fields, "is_map": is_map}
        for nb in nested:
            parse_msg(nb, full)

    data = (ROOT / "assets" / "dish.protoset").read_bytes()
    for f, wt, v in iter_proto_fields(data):
        if f == 1 and wt == 2:
            pkg = ""
            mlist = []
            for ff, fwt, fv in iter_proto_fields(v):
                if ff == 2 and fwt == 2:
                    pkg = fv.decode("utf-8", "ignore")
                elif ff == 4 and fwt == 2:
                    mlist.append(fv)
            for mb in mlist:
                parse_msg(mb, pkg)
    _PROTOSET_CACHE = msgs
    return msgs


def _poison_string(field_name: str, target: str) -> str:
    low = field_name.lower()
    if "ipv6" in low:
        return "2605:59c8:1234::/56"
    if "ipv4" in low:
        return "100.64.0.1/10"
    if "domain" in low:
        return "secret.example.com:443"
    if low in ("id", "dish_id", "build_id", "router_id") or low.endswith("_id"):
        return f"prefix_ut-marker-999_{target}"
    if "mac" in low or "bssid" in low:
        return "AA:BB:CC:DD:EE:FF"
    if "ip" in low or "address" in low:
        return "203.0.113.5:443"
    if "cert" in low or "key" in low or "secret" in low or "password" in low or "token" in low:
        return f"MARKER_SECRET_XYZ_{field_name}"
    return f"MARKER_SECRET_XYZ_{field_name}"


def encode_poisoned_status(msg_full_name: str, target: str) -> bytes:
    """Walk assets/dish.protoset recursively and populate EVERY string and bytes
    field in DishGetStatusResponse / WifiGetStatusResponse with marker values."""
    msgs = load_protoset_messages()

    def build(name: str, depth: int, seen: tuple) -> bytes:
        info = msgs.get(name)
        if not info or info["is_map"] or depth > 3 or name in seen:
            return b""
        out = b""
        used_oneofs = set()
        for fn, num, label, ftype, tname, oneof in info["fields"]:
            if oneof is not None:
                if oneof in used_oneofs:
                    continue
                # Prefer string/bytes/message field if present in oneof? First is deterministic.
                used_oneofs.add(oneof)
            if fn == "uptime_s" and ftype in (3, 4, 5, 13):
                out += f_varint(num, 54321)
            elif ftype == 9:  # TYPE_STRING
                out += f_str(num, _poison_string(fn, target))
            elif ftype == 12:  # TYPE_BYTES
                out += f_bytes(num, f"MARKER_SECRET_XYZ_BYTES_{fn}".encode("utf-8"))
            elif ftype == 11:  # TYPE_MESSAGE
                sub = build(tname, depth + 1, seen + (name,))
                if sub:
                    out += f_bytes(num, sub)
            elif ftype == 14 and fn == "has_actuators":
                out += f_varint(num, 1)
            elif ftype == 8 and label == 1 and name.endswith("Alerts"):
                out += f_bool(num, False)
        return out

    raw = build(msg_full_name, 0, ())
    if msg_full_name == "SpaceX.API.Device.DishGetStatusResponse":
        # Add CONTROLLER entry so Uplook discovers the router and fetches the poisoned WifiGetStatusResponse too.
        router_info = f_varint(1, 1)  # CONTROLLER
        ds_entry = f_str(1, ROUTER_ID) + f_bytes(2, router_info)
        raw += f_bytes(1050, ds_entry) + f_str(1040, ROUTER_ID)
    return raw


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
        self.router_get_config_calls = 0
        self.router_set_config_calls = 0
        self.write_history = []
        self.test_id = 42
        self.started = False
        # Dynamic controls for multi-phase scenarios (127.0.0.1 only).
        self.dish_phase = "online"
        self.force_expired = False
        self.list_mutated_once = False
        self.drop_next_write_reply = False
        self.fail_readback_after_write = False
        self.short_list_step = 0
        self.hide_block_cids = set()
        self.dish_get_config_calls = 0
        self.dish_set_config_calls = 0
        self.dish_write_history = []
        self.dish_config_mode = "normal"
        self.maint_mode = "normal"
        self.debug_poison = False
        self.has_actuators = 0
        self.stow_requested = False
        self.reboot_calls = 0
        self.clear_map_calls = 0
        self.maint_history = []
        self.sleep_outages = []
        self.custom_reported_ms = None
        self.dish_configs = {
            DISH_ID: default_dish_config(),
            DISH_ID_2: default_dish_config(),
        }
        self.country_code = "US"
        self.nameservers = []
        self.mesh_configs = {
            "Router-mesh-001": {
                "displayName": "Office Mesh",
                "auth": 2,  # MESH_AUTH_TRUSTED
                "incarnation": 3,
                "hardwareVersion": "v3_proto",
            },
            "Router-mesh-002": {
                "displayName": "Garage Node",
                "auth": 1,  # MESH_AUTH_NEW
                "incarnation": 1,
                "hardwareVersion": "v3_proto",
            },
        }
        # Initial router clientConfigs with multiple devices, schedules, and groups.
        self.client_configs = [
            {
                "clientId": 101,
                "macAddress": "AA:BB:CC:00:00:01",
                "givenName": "Desk Laptop",
                "weeklyBlockSchedules": [],
                "groupId": "",
            },
            {
                "clientId": 102,
                "macAddress": "AA:BB:CC:00:00:02",
                "givenName": "Porch Lamp",
                "weeklyBlockSchedules": [
                    {
                        "groupId": "bedtime",
                        "blockRanges": [{"startMinutes": 1380, "endMinutes": 1440}],
                    }
                ],
                "groupId": "outdoor",
            },
            {
                "clientId": 103,
                "macAddress": "AA:BB:CC:00:00:03",
                "givenName": "Kids Tablet",
                "weeklyBlockSchedules": [
                    {
                        "groupId": "homework",
                        "blockRanges": [{"startMinutes": 960, "endMinutes": 1080}],
                    }
                ],
                "groupId": "kids",
            },
        ]
        if scenario == "write-host-twice":
            self.client_configs.append(
                {
                    "clientId": 104,
                    "macAddress": "AA:BB:CC:00:00:04",
                    "givenName": "Mac Ethernet",
                    "weeklyBlockSchedules": [],
                    "groupId": "",
                }
            )
        if scenario in ("write-missing-unnamed", "write-empty-unnamed"):
            for c in self.client_configs:
                c["givenName"] = ""
                c["weeklyBlockSchedules"] = []
                c["groupId"] = ""
        if scenario == "write-refused-paused":
            for c in self.client_configs:
                if c["clientId"] == 102:
                    c["weeklyBlockSchedules"].append(
                        {
                            "groupId": "_permanent",
                            "blockRanges": [{"startMinutes": 0, "endMinutes": 10080}],
                        }
                    )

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
                "routerGetConfig": self.router_get_config_calls,
                "routerSetConfig": self.router_set_config_calls,
                "writeHistory": self.write_history,
                "clientConfigs": self.client_configs,
                "dishGetConfig": self.dish_get_config_calls,
                "dishSetConfig": self.dish_set_config_calls,
                "dishWriteHistory": self.dish_write_history,
                "dishConfigs": self.dish_configs,
                "dishConfigMode": self.dish_config_mode,
                "maintMode": self.maint_mode,
                "debugPoison": self.debug_poison,
                "hasActuators": self.has_actuators,
                "rebootCalls": self.reboot_calls,
                "clearMapCalls": self.clear_map_calls,
                "maintHistory": self.maint_history,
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
            if self.path.startswith("/__block/"):
                parts = self.path.removeprefix("/__block/").strip().split("/")
                if len(parts) == 2 and parts[0].isdigit() and parts[1] in ("0", "1"):
                    cid = int(parts[0])
                    blocked = parts[1] == "1"
                    with state.lock:
                        for c in state.client_configs:
                            if c["clientId"] == cid:
                                scheds = [s for s in c["weeklyBlockSchedules"] if s["groupId"] != "_permanent"]
                                if blocked:
                                    scheds.append(
                                        {
                                            "groupId": "_permanent",
                                            "blockRanges": [{"startMinutes": 0, "endMinutes": 10080}],
                                        }
                                    )
                                c["weeklyBlockSchedules"] = scheds
                    self.send_json({"ok": True, "clientId": cid, "blocked": blocked})
                    return
                self.send_response(400)
                self.end_headers()
                return
            if self.path.startswith("/__hide_block/"):
                parts = self.path.removeprefix("/__hide_block/").strip().split("/")
                if len(parts) == 2 and parts[0].isdigit() and parts[1] in ("0", "1"):
                    cid = int(parts[0])
                    hide = parts[1] == "1"
                    with state.lock:
                        if hide:
                            state.hide_block_cids.add(cid)
                        else:
                            state.hide_block_cids.discard(cid)
                    self.send_json({"ok": True, "clientId": cid, "hideBlock": hide})
                    return
                self.send_response(400)
                self.end_headers()
                return
            if self.path.startswith("/__dish_cfg_mode/"):
                mode = self.path.removeprefix("/__dish_cfg_mode/").strip()
                with state.lock:
                    state.dish_config_mode = mode
                self.send_json({"ok": True, "dishConfigMode": mode})
                return
            if self.path.startswith("/__maint_mode/"):
                mode = self.path.removeprefix("/__maint_mode/").strip()
                with state.lock:
                    state.maint_mode = mode
                self.send_json({"ok": True, "maintMode": mode})
                return
            if self.path.startswith("/__debug_poison/"):
                val = self.path.removeprefix("/__debug_poison/").strip() == "1"
                with state.lock:
                    state.debug_poison = val
                self.send_json({"ok": True, "debugPoison": val})
                return
            if self.path.startswith("/__set_motors/"):
                val = self.path.removeprefix("/__set_motors/").strip().lower()
                enum_val = {"yes": 1, "no": 2, "unknown": 0}.get(val, 0)
                with state.lock:
                    state.has_actuators = enum_val
                self.send_json({"ok": True, "hasActuators": enum_val})
                return
            if self.path.startswith("/__set_dish_cfg/"):
                parts = self.path.removeprefix("/__set_dish_cfg/").strip().split("/")
                if len(parts) == 3:
                    dish, field, raw_val = parts
                    with state.lock:
                        cfg = state.dish_configs.setdefault(dish, default_dish_config())
                        if field in ("powerSaveMode", "swupdateThreeDayDeferralEnabled"):
                            cfg[field] = raw_val in ("1", "true", "True")
                        else:
                            cfg[field] = int(raw_val)
                    self.send_json({"ok": True, "dish": dish, "field": field, "value": raw_val})
                    return
                self.send_response(400)
                self.end_headers()
                return
            if self.path.startswith("/__add_sleep_outage/"):
                raw_s = self.path.removeprefix("/__add_sleep_outage/").strip()
                if raw_s.isdigit():
                    dur_s = int(raw_s)
                    now_gps_ns = int(time.time() * 1e9) - 315_964_800_000_000_000
                    start_gps_ns = now_gps_ns - (dur_s + 60) * 1_000_000_000
                    with state.lock:
                        state.sleep_outages.append((start_gps_ns, dur_s * 1_000_000_000))
                    self.send_json({"ok": True, "durationS": dur_s})
                    return
                self.send_response(400)
                self.end_headers()
                return
            if self.path.startswith("/__set_reported_ms/"):
                raw_ms = self.path.removeprefix("/__set_reported_ms/").strip()
                if raw_ms == "clear":
                    with state.lock:
                        state.custom_reported_ms = None
                    self.send_json({"ok": True, "reportedMs": None})
                    return
                try:
                    ms = int(float(raw_ms))
                    with state.lock:
                        state.custom_reported_ms = ms
                    self.send_json({"ok": True, "reportedMs": ms})
                except ValueError:
                    self.send_response(400)
                    self.end_headers()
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
                        custom_ms = state.custom_reported_ms
                    if custom_ms is not None:
                        rows = [["u", DISH_ID, str(custom_ms * 1_000_000), 54321, 0.96]]
                    elif phase == "offline":
                        rows = [["u", DISH_ID, str(offline_ns), 54321, 0.96]]
                    elif phase == "quiet":
                        rows = [["u", DISH_ID, str(quiet_ns), 0, 0.0]]
                    else:
                        rows = [["u", DISH_ID, str(now_ns), 54321, 0.96]]
                elif state.scenario in ("two-dishes", "write-two-dishes"):
                    rows = [
                        ["u", DISH_ID, str(now_ns), 54321, 0.96],
                        ["u", DISH_ID_2, str(now_ns if state.scenario == "write-two-dishes" else quiet_ns), 54321, 0.96],
                    ]
                else:
                    with state.lock:
                        ts_ns = (
                            state.custom_reported_ms * 1_000_000
                            if state.custom_reported_ms is not None
                            else now_ns
                        )
                    rows = [["u", DISH_ID, str(ts_ns), 54321, 0.96]]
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
                target, op, op_payload, saw_1009 = parse_request(msg)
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
                framed = self.handle_op(state, target, router_id, op, op_payload)
                if framed is None:
                    # Drop the connection after applying the write to simulate a lost reply.
                    self.drop_connection()
                    return
                if isinstance(framed, tuple) and framed[0] == "HTTP":
                    _, status_code, body_bytes = framed
                    self.send_response(status_code)
                    self.send_header("Content-Type", "text/plain")
                    self.send_header("Content-Length", str(len(body_bytes)))
                    self.end_headers()
                    self.wfile.write(body_bytes)
                    return
                self.send_grpc(framed)
                return
            self.send_response(404)
            self.end_headers()

        def handle_op(self, st: State, target: str, router_id: str, op, op_payload=b""):
            sc = st.scenario
            if op == 1004:  # getStatus
                if target.startswith("Router"):
                    with st.lock:
                        st.router_status_calls += 1
                        poison = st.debug_poison
                    if poison:
                        return grpc_frame(f_bytes(3004, encode_poisoned_status("SpaceX.API.Device.WifiGetStatusResponse", target)))
                    return grpc_frame(encode_wifi_status(target, sc))
                with st.lock:
                    st.dish_status_calls += 1
                    refusing = st.is_dish_refusing()
                    poison = st.debug_poison
                if refusing:
                    print(f"[fake-starlink:{sc}] returning UNAVAILABLE for dish status", flush=True)
                    return grpc_frame(b"", status=14, message="dish unreachable")
                if poison:
                    return grpc_frame(f_bytes(2004, encode_poisoned_status("SpaceX.API.Device.DishGetStatusResponse", target)))
                with st.lock:
                    motors = st.has_actuators
                    stowed = st.stow_requested
                return grpc_frame(encode_dish_status(target, router_id, sc, motors, stowed))
            if op == 1001:  # reboot (dish or router)
                with st.lock:
                    st.reboot_calls += 1
                    st.maint_history.append({"op": "reboot", "target": target})
                    mode = st.maint_mode
                    if mode == "refused":
                        return grpc_frame(b"", status=7, message="permission denied")
                    if mode == "grpc-12":
                        return grpc_frame(b"", status=12, message="unimplemented")
                    if mode == "http-429":
                        return ("HTTP", 429, b"rate limited")
                    if mode == "http-500":
                        return ("HTTP", 500, b"internal server error")
                    if mode == "lost":
                        return None
                    if mode == "http-504":
                        return ("HTTP", 504, b"gateway timeout")
                    if mode == "status14":
                        return grpc_frame(b"", status=14, message="unavailable")
                    if mode == "expired-after-send":
                        st.force_expired = True
                        return grpc_frame(b"", status=16, message="unauthenticated")
                return grpc_frame(f_bytes(1001, b""))
            if op == 2017:  # dishClearObstructionMap
                with st.lock:
                    st.clear_map_calls += 1
                    st.maint_history.append({"op": "dishClearObstructionMap", "target": target})
                    mode = st.maint_mode
                    if mode == "refused":
                        return grpc_frame(b"", status=7, message="permission denied")
                    if mode == "grpc-12":
                        return grpc_frame(b"", status=12, message="unimplemented")
                    if mode == "http-429":
                        return ("HTTP", 429, b"rate limited")
                    if mode == "http-500":
                        return ("HTTP", 500, b"internal server error")
                    if mode == "lost":
                        return None
                    if mode == "http-504":
                        return ("HTTP", 504, b"gateway timeout")
                    if mode == "status14":
                        return grpc_frame(b"", status=14, message="unavailable")
                    if mode == "expired-after-send":
                        st.force_expired = True
                        return grpc_frame(b"", status=16, message="unauthenticated")
                return grpc_frame(f_bytes(2015, b""))
            if op == 1007:  # getHistory
                if target.startswith("Router"):
                    return grpc_frame(f_bytes(3006, b""))
                with st.lock:
                    st.dish_history_calls += 1
                    polls = st.dish_history_calls
                    refusing = st.is_dish_refusing()
                    sleep_outages = list(st.sleep_outages)
                if refusing:
                    return grpc_frame(b"", status=14, message="dish unreachable")
                return grpc_frame(encode_dish_history(sc, polls, st.base_gps_ns, sleep_outages))
            if op == 2008:  # dishGetObstructionMap
                return grpc_frame(encode_obstruction_map())
            if op == 2011:  # dishGetConfig
                with st.lock:
                    st.dish_get_config_calls += 1
                    mode = st.dish_config_mode
                    if mode == "offline" or st.is_dish_refusing():
                        return grpc_frame(b"", status=14, message="dish unreachable")
                    if mode == "read-fail":
                        return grpc_frame(b"", status=13, message="config read failed")
                    cfg = dict(st.dish_configs.setdefault(target, default_dish_config()))
                return grpc_frame(encode_dish_get_config_response(cfg))
            if op == 2010:  # dishSetConfig
                sent = decode_dish_set_config(op_payload)
                with st.lock:
                    st.dish_set_config_calls += 1
                    st.dish_write_history.append({"target": target, "sent": dict(sent)})
                    mode = st.dish_config_mode
                    if mode == "offline" or st.is_dish_refusing():
                        return grpc_frame(b"", status=14, message="dish unreachable")
                    if mode == "refused":
                        return grpc_frame(b"", status=7, message="permission denied")
                    cfg = st.dish_configs.setdefault(target, default_dish_config())
                    apply_change = mode not in (
                        "no-effect",
                        "lost-not-applied",
                        "http-504-not-applied",
                        "status4-not-applied",
                        "status14-not-applied",
                        "unreadable-not-applied",
                    )
                    if apply_change:
                        if sent.get("applySnowMeltMode"):
                            cfg["snowMeltMode"] = sent.get("snowMeltMode", 0)
                        if sent.get("applyPowerSaveMode"):
                            cfg["powerSaveMode"] = sent.get("powerSaveMode", False)
                        if sent.get("applyPowerSaveStartMinutes"):
                            cfg["powerSaveStartMinutes"] = sent.get("powerSaveStartMinutes", 0)
                        if sent.get("applyPowerSaveDurationMinutes"):
                            cfg["powerSaveDurationMinutes"] = sent.get("powerSaveDurationMinutes", 0)
                        if sent.get("applySwupdateRebootHour"):
                            cfg["swupdateRebootHour"] = sent.get("swupdateRebootHour", 0)
                        if sent.get("applySwupdateThreeDayDeferralEnabled"):
                            cfg["swupdateThreeDayDeferralEnabled"] = sent.get(
                                "swupdateThreeDayDeferralEnabled", False
                            )
                    updated = dict(cfg)
                    if mode in ("lost-applied", "lost-not-applied"):
                        return None
                    if mode in ("http-504-applied", "http-504-not-applied"):
                        return ("HTTP", 504, b"gateway timeout")
                    if mode in ("status4-applied", "status4-not-applied"):
                        return grpc_frame(b"", status=4, message="deadline exceeded")
                    if mode in ("status14-applied", "status14-not-applied"):
                        return grpc_frame(b"", status=14, message="unavailable")
                    if mode in ("unreadable-applied", "unreadable-not-applied"):
                        return ("HTTP", 200, b"\x00\x00\x00\x00\x04\xff\xff\xff\xff")
                    if mode == "expired-after-send":
                        st.force_expired = True
                        return grpc_frame(b"", status=16, message="unauthenticated")
                if mode == "slow-save":
                    time.sleep(1.5)
                return grpc_frame(encode_dish_set_config_response(updated))
            if op == 3002:  # wifiGetClients
                with st.lock:
                    st.router_clients_calls += 1
                    use_cfgs = list(st.client_configs) if sc.startswith("write-") or sc == "router-writes" else None
                    hide_cids = set(st.hide_block_cids)
                return grpc_frame(encode_wifi_clients(sc, use_cfgs, hide_cids))
            if op == 3009:  # wifiGetConfig
                with st.lock:
                    st.router_get_config_calls += 1
                    n_get = st.router_get_config_calls
                    if sc == "write-dish-offline":
                        return grpc_frame(b"", status=14, message="dish unreachable")
                    if sc == "write-lost-reply-no-readback" and st.router_set_config_calls > 0:
                        return grpc_frame(b"", status=14, message="read-back unavailable")
                    if sc == "write-expired-after-send" and st.router_set_config_calls > 0:
                        return grpc_frame(b"", status=16, message="unauthenticated")
                    if sc in ("write-missing-list", "write-empty-list", "write-missing-unnamed", "write-empty-unnamed"):
                        return grpc_frame(encode_wifi_config_response(None if "missing" in sc else []))
                    if sc == "write-save-disconnected":
                        cfgs = json.loads(json.dumps(st.client_configs))
                        cfgs.append(
                            {
                                "clientId": 109,
                                "macAddress": "AA:BB:CC:00:00:09",
                                "givenName": "Spare Camera",
                                "weeklyBlockSchedules": [
                                    {
                                        "groupId": "night",
                                        "blockRanges": [{"startMinutes": 0, "endMinutes": 360}],
                                    }
                                ],
                                "groupId": "cams",
                            }
                        )
                        return grpc_frame(encode_wifi_config_response(cfgs))
                    if sc == "write-missing-disconnected":
                        cfgs = json.loads(json.dumps(st.client_configs))
                        return grpc_frame(encode_wifi_config_response(cfgs))
                    if sc == "write-short-list":
                        st.short_list_step += 1
                        if st.short_list_step <= 2:
                            # First write's pre-read and read-back see all 3 saved devices.
                            cfgs = json.loads(json.dumps(st.client_configs))
                        else:
                            # Subsequent read drops device 103 unexpectedly!
                            cfgs = [c for c in json.loads(json.dumps(st.client_configs)) if c["clientId"] != 103]
                        return grpc_frame(encode_wifi_config_response(cfgs))
                    cfgs = json.loads(json.dumps(st.client_configs))
                    mesh = json.loads(json.dumps(st.mesh_configs))
                    ns = list(st.nameservers)
                    cc = st.country_code
                return grpc_frame(encode_wifi_config_response(cfgs, cc, mesh, ns))
            if op == 3001:  # wifiSetConfig
                apply_clients, new_clients, apply_mesh, new_mesh, apply_ns, new_ns = (
                    decode_wifi_set_config_ext(op_payload)
                )
                with st.lock:
                    st.router_set_config_calls += 1
                    st.write_history.append(
                        {
                            "target": target,
                            "applyClientConfigs": apply_clients,
                            "clientConfigs": new_clients,
                            "applyMeshConfigs": apply_mesh,
                            "meshConfigs": new_mesh,
                            "applyNameservers": apply_ns,
                            "nameservers": new_ns,
                        }
                    )
                    if sc == "write-dish-offline":
                        return grpc_frame(b"", status=14, message="dish unreachable")
                    if sc in ("write-refused", "write-refused-paused"):
                        return grpc_frame(b"", status=7, message="write refused by router")
                    if sc == "write-no-effect":
                        # Accepts OK but silently drops the change (read-back must catch this).
                        return grpc_frame(
                            encode_wifi_set_config_response(
                                st.client_configs, st.country_code, st.mesh_configs, st.nameservers
                            )
                        )
                    if sc == "write-list-changed" and not st.list_mutated_once:
                        st.list_mutated_once = True
                        st.client_configs.append(
                            {
                                "clientId": 105,
                                "macAddress": "AA:BB:CC:00:00:05",
                                "givenName": "Guest Tablet",
                                "weeklyBlockSchedules": [],
                                "groupId": "",
                            }
                        )
                        return grpc_frame(b"", status=10, message="config changed concurrently")
                    if sc in ("write-lost-reply-applied", "write-lost-reply-no-readback"):
                        if apply_clients:
                            st.client_configs = new_clients
                        if apply_mesh:
                            st.mesh_configs = new_mesh
                        if apply_ns:
                            st.nameservers = new_ns
                        return None  # Drop TCP connection after applying!
                    if sc == "write-lost-reply-status14":
                        if apply_clients:
                            st.client_configs = new_clients
                        if apply_mesh:
                            st.mesh_configs = new_mesh
                        if apply_ns:
                            st.nameservers = new_ns
                        return grpc_frame(b"", status=14, message="relay timeout after send")
                    if sc == "write-expired-after-send":
                        if apply_clients:
                            st.client_configs = new_clients
                        if apply_mesh:
                            st.mesh_configs = new_mesh
                        if apply_ns:
                            st.nameservers = new_ns
                        return grpc_frame(b"", status=16, message="session expired after send")
                    if sc == "write-http-504-applied":
                        if apply_clients:
                            st.client_configs = new_clients
                        if apply_mesh:
                            st.mesh_configs = new_mesh
                        if apply_ns:
                            st.nameservers = new_ns
                        return ("HTTP", 504, b"Gateway Timeout")
                    if sc == "write-http-504-not-applied":
                        return ("HTTP", 504, b"Gateway Timeout")
                    if sc == "write-unreadable-applied":
                        if apply_clients:
                            st.client_configs = new_clients
                        if apply_mesh:
                            st.mesh_configs = new_mesh
                        if apply_ns:
                            st.nameservers = new_ns
                        return ("HTTP", 200, b"\x00\x00\x00\x00\xfftruncated")
                    if sc == "write-corrupt-other-no-effect":
                        # Leaves target unchanged, silently erases 101's name for read-back!
                        for c in st.client_configs:
                            if c["clientId"] == 101:
                                c["givenName"] = ""
                        return grpc_frame(
                            encode_wifi_set_config_response(
                                st.client_configs, st.country_code, st.mesh_configs, st.nameservers
                            )
                        )
                    if sc == "write-corrupt-other":
                        if apply_clients:
                            st.client_configs = new_clients
                        # Silently erase device 101's name in the router state for read-back!
                        for c in st.client_configs:
                            if c["clientId"] == 101:
                                c["givenName"] = ""
                        cfgs = json.loads(json.dumps(st.client_configs))
                        return grpc_frame(
                            encode_wifi_set_config_response(
                                cfgs, st.country_code, st.mesh_configs, st.nameservers
                            )
                        )
                    if apply_clients:
                        st.client_configs = new_clients
                    if apply_mesh:
                        st.mesh_configs = new_mesh
                        if sc == "write-mesh-drops-other":
                            st.mesh_configs.pop("Router-mesh-002", None)
                    if apply_ns:
                        st.nameservers = new_ns
                    cfgs = json.loads(json.dumps(st.client_configs))
                    mesh = json.loads(json.dumps(st.mesh_configs))
                    ns = list(st.nameservers)
                    cc = st.country_code
                return grpc_frame(encode_wifi_set_config_response(cfgs, cc, mesh, ns))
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
