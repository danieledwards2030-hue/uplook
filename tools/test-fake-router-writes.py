#!/usr/bin/env python3
"""Tests all fake router write scenarios before any Rust write code is added.

Covers:
1. Successful pause & unpause (preserves other devices and custom schedules)
2. Successful rename (preserves other devices and schedules)
3. Refused write (gRPC status 7, state unchanged, no retry)
4. Write that accepts OK but has no effect (caught by read-back)
5. Device list changed mid-write (re-read keeps newly joined device intact)
6. Dish offline during write (fails cleanly, nothing applied)
7. Field 1009 (get_ping) strictly refused
"""

import json
import struct
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))

import importlib.util

spec = importlib.util.spec_from_file_location("fake_starlink", ROOT / "tools" / "fake-starlink.py")
fs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fs)

ROUTER = fs.ROUTER_ID


def grpc_call(port: int, target: str, op_field: int, op_payload: bytes = b""):
    req_msg = fs.f_str(13, target) + fs.f_bytes(op_field, op_payload)
    body = b"\x00" + struct.pack(">I", len(req_msg)) + req_msg
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/api/SpaceX.API.Device.Device/Handle",
        data=body,
        headers={"Content-Type": "application/grpc-web+proto", "X-Grpc-Web": "1"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        raw = resp.read()
    pos = 0
    payload = b""
    status = 0
    message = ""
    while pos + 5 <= len(raw):
        flag = raw[pos]
        ln = struct.unpack(">I", raw[pos + 1 : pos + 5])[0]
        chunk = raw[pos + 5 : pos + 5 + ln]
        pos += 5 + ln
        if flag == 0:
            payload += chunk
        elif flag & 0x80:
            for line in chunk.decode("utf-8", "ignore").splitlines():
                if line.startswith("grpc-status:"):
                    status = int(line.split(":", 1)[1].strip())
                elif line.startswith("grpc-message:"):
                    message = line.split(":", 1)[1].strip()
    return status, message, payload


def decode_get_config(payload: bytes):
    for f, wt, v in fs.iter_proto_fields(payload):
        if f == 3009 and wt == 2:
            for cf, cwt, cv in fs.iter_proto_fields(v):
                if cf == 1 and cwt == 2:
                    out = []
                    for wf, wwt, wv in fs.iter_proto_fields(cv):
                        if wf == 74 and wwt == 2:
                            out.append(fs.decode_client_config(wv))
                    return out
    return []


def encode_set_client_configs(client_configs: list) -> bytes:
    wc = fs.f_bool(1089, True)
    for c in client_configs:
        wc += fs.f_bytes(74, fs.encode_client_config(c))
    return fs.f_bytes(1, wc)


def get_stats(port: int):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/__stats", timeout=5) as r:
        return json.loads(r.read().decode())


def with_server(scenario: str, fn):
    srv = subprocess.Popen(
        [sys.executable, str(ROOT / "tools" / "fake-starlink.py"), "--port", "0", "--scenario", scenario],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        line = srv.stdout.readline()
        port = int(line.split("PORT=")[1].split()[0])
        fn(port)
        stats = get_stats(port)
        assert stats["getPing1009"] == 0, f"{scenario}: get_ping 1009 sent!"
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def set_paused(cfgs: list, client_id: int, paused: bool) -> list:
    out = json.loads(json.dumps(cfgs))
    for c in out:
        if c["clientId"] == client_id:
            scheds = [s for s in c["weeklyBlockSchedules"] if s["groupId"] != "_permanent"]
            if paused:
                scheds.append(
                    {
                        "groupId": "_permanent",
                        "blockRanges": [{"startMinutes": 0, "endMinutes": 10080}],
                    }
                )
            c["weeklyBlockSchedules"] = scheds
    return out


def set_name(cfgs: list, client_id: int, new_name: str) -> list:
    out = json.loads(json.dumps(cfgs))
    for c in out:
        if c["clientId"] == client_id:
            c["givenName"] = new_name
    return out


def test_success(port: int):
    st, _, p = grpc_call(port, ROUTER, 3009)
    assert st == 0
    cfgs = decode_get_config(p)
    assert len(cfgs) == 3

    # Pause 102 (has existing bedtime schedule — must keep it!)
    updated = set_paused(cfgs, 102, True)
    st, _, _ = grpc_call(port, ROUTER, 3001, encode_set_client_configs(updated))
    assert st == 0
    st, _, p = grpc_call(port, ROUTER, 3009)
    assert st == 0
    after = decode_get_config(p)
    c101 = [c for c in after if c["clientId"] == 101][0]
    c102 = [c for c in after if c["clientId"] == 102][0]
    assert c101["givenName"] == "Desk Laptop"
    assert any(s["groupId"] == "bedtime" for s in c102["weeklyBlockSchedules"])
    assert fs.is_permanently_blocked(c102)

    # Unpause 102 (keeps bedtime!)
    updated = set_paused(after, 102, False)
    st, _, _ = grpc_call(port, ROUTER, 3001, encode_set_client_configs(updated))
    assert st == 0
    _, _, p = grpc_call(port, ROUTER, 3009)
    c102 = [c for c in decode_get_config(p) if c["clientId"] == 102][0]
    assert not fs.is_permanently_blocked(c102)
    assert any(s["groupId"] == "bedtime" for s in c102["weeklyBlockSchedules"])

    # Rename 101 (preserves 102!)
    updated = set_name(decode_get_config(p), 101, "Work Mac")
    st, _, _ = grpc_call(port, ROUTER, 3001, encode_set_client_configs(updated))
    assert st == 0
    _, _, p = grpc_call(port, ROUTER, 3009)
    after = decode_get_config(p)
    assert [c for c in after if c["clientId"] == 101][0]["givenName"] == "Work Mac"
    assert [c for c in after if c["clientId"] == 102][0]["givenName"] == "Porch Lamp"
    print("pass: router-writes (pause, unpause, rename, preserve other entries & schedules)")


def test_refused(port: int):
    _, _, p = grpc_call(port, ROUTER, 3009)
    cfgs = decode_get_config(p)
    updated = set_paused(cfgs, 102, True)
    st, msg, _ = grpc_call(port, ROUTER, 3001, encode_set_client_configs(updated))
    assert st == 7 and "refused" in msg.lower()
    stats = get_stats(port)
    assert stats["routerSetConfig"] == 1
    assert not fs.is_permanently_blocked(
        [c for c in stats["clientConfigs"] if c["clientId"] == 102][0]
    )
    print("pass: write-refused (status 7, state unchanged)")


def test_no_effect(port: int):
    _, _, p = grpc_call(port, ROUTER, 3009)
    cfgs = decode_get_config(p)
    updated = set_paused(cfgs, 102, True)
    st, _, _ = grpc_call(port, ROUTER, 3001, encode_set_client_configs(updated))
    assert st == 0
    _, _, p = grpc_call(port, ROUTER, 3009)
    c102 = [c for c in decode_get_config(p) if c["clientId"] == 102][0]
    assert not fs.is_permanently_blocked(c102), "no-effect must leave paused=False on read-back"
    print("pass: write-no-effect (read-back detects change did not take effect)")


def test_list_changed(port: int):
    _, _, p = grpc_call(port, ROUTER, 3009)
    cfgs = decode_get_config(p)
    updated = set_paused(cfgs, 102, True)
    st, _, _ = grpc_call(port, ROUTER, 3001, encode_set_client_configs(updated))
    assert st == 10, f"expected ABORTED (10) on concurrent change, got {st}"
    _, _, p = grpc_call(port, ROUTER, 3009)
    fresh = decode_get_config(p)
    assert any(c["clientId"] == 105 for c in fresh), "new device 105 must appear after re-read"
    print("pass: write-list-changed (concurrent change aborts and re-read reveals new device)")


def test_dish_offline(port: int):
    st, _, _ = grpc_call(port, ROUTER, 3009)
    assert st == 14
    st, _, _ = grpc_call(port, ROUTER, 3001, b"")
    assert st == 14
    print("pass: write-dish-offline (status 14 on read and write)")


def test_forbids_1009(port: int):
    st, msg, _ = grpc_call(port, ROUTER, 1009, b"")
    assert st == 3 and "1009" in msg
    print("pass: field 1009 (get_ping) strictly refused")


def main():
    with_server("router-writes", test_success)
    with_server("write-refused", test_refused)
    with_server("write-no-effect", test_no_effect)
    with_server("write-list-changed", test_list_changed)
    with_server("write-dish-offline", test_dish_offline)
    # Verify 1009 refusal separately (expected getPing1009 == 1).
    srv = subprocess.Popen(
        [sys.executable, str(ROOT / "tools" / "fake-starlink.py"), "--port", "0", "--scenario", "router-writes"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        port = int(srv.stdout.readline().split("PORT=")[1].split()[0])
        test_forbids_1009(port)
    finally:
        srv.terminate()
        srv.wait(timeout=5)
    print("ALL FAKE ROUTER WRITE TESTS PASSED")


if __name__ == "__main__":
    main()
