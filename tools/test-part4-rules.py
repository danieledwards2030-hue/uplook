#!/usr/bin/env python3
"""Runs all Part 4 fake-router tests (including real `uplook --record`) and prints
config reads (`routerGetConfig`), writes (`routerSetConfig`), and `getPing1009=0`."""

import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HARNESS = ROOT / "target" / "debug" / "examples" / "part4_rules_test"
UPLOOK = ROOT / "target" / "debug" / "uplook"
DISH = "ut-fake-001"
ROUTER = "Router-fake-001"


def get_stats(port: int):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/__stats", timeout=5) as r:
        return json.loads(r.read().decode())


def seed_rule(folder: Path, client_key: str, client_id: int, label: str, mac: str):
    now_ms = time.time() * 1000.0
    rk = f"device:{client_key}"
    data = {
        "dishes": {
            DISH: {
                "rules": [
                    {
                        "clientKey": client_key,
                        "allocationBytes": 0.0,
                        "autoPause": True,
                        "cycle": {"kind": "daily"},
                        "anchorRx": 0.0,
                        "anchorTx": 0.0,
                        "observedRx": 0.0,
                        "observedTx": 0.0,
                        "periodStartMs": now_ms - 60000.0,
                        "periodEndMs": now_ms + 86400000.0,
                        "actedThisCycle": False,
                        "createdMs": now_ms - 60000.0,
                        "schedule": {
                            "mode": "block",
                            "windows": [
                                {
                                    "weekdays": [0, 1, 2, 3, 4, 5, 6],
                                    "startMinute": 0,
                                    "endMinute": 1440,
                                }
                            ],
                        },
                    }
                ],
                "meta": {
                    rk: {
                        "label": label,
                        "clientId": client_id,
                        "macAddress": mac,
                        "enabled": True,
                    }
                },
                "groups": [],
                "pauses": {},
                "ownership": {},
                "joined": [],
                "routerId": ROUTER,
                "lastClients": [],
            }
        }
    }
    (folder / "rules.json").write_text(json.dumps(data))


def run_case(case: str, scenario: str, expected_writes: int = None):
    assert HARNESS.exists(), f"missing {HARNESS}"
    with tempfile.TemporaryDirectory(prefix=f"uplook-p4-{case}-") as tmp:
        srv = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "tools" / "fake-starlink.py"),
                "--port",
                "0",
                "--scenario",
                scenario,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            line = srv.stdout.readline()
            port = int(line.split("PORT=")[1].split()[0])
            res = subprocess.run(
                [str(HARNESS), case, str(port), tmp],
                capture_output=True,
                text=True,
                timeout=30,
            )
            stats = get_stats(port)
            if res.returncode != 0:
                print(f"FAIL {case}:\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}")
                sys.exit(res.returncode)
            assert stats["getPing1009"] == 0, f"{case}: get_ping 1009 sent!"
            if expected_writes is not None:
                assert stats["routerSetConfig"] == expected_writes, (
                    f"{case}: expected {expected_writes} writes, got {stats['routerSetConfig']}"
                )
            print(
                f"{res.stdout.strip()} "
                f"(configReads={stats['routerGetConfig']}, writes={stats['routerSetConfig']}, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_real_recorder_case(name: str, scenario: str, host_ip: str, prefs_host: str, target_key: str, target_id: int, target_label: str, target_mac: str, expect_paused: bool, expect_waiting: bool = False):
    """Runs the real `uplook --record` binary end-to-end against fake-starlink.py."""
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix=f"uplook-rec-{name}-") as tmp:
        xdg = Path(tmp)
        data_dir = xdg / "uplook"
        data_dir.mkdir(mode=0o700)
        if prefs_host is not None:
            prefs = {"dishes": {DISH: {"hostClientKey": prefs_host, "joined": []}}}
            (data_dir / "device-prefs.json").write_text(json.dumps(prefs))
        seed_rule(data_dir, target_key, target_id, target_label, target_mac)

        srv = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "tools" / "fake-starlink.py"),
                "--port",
                "0",
                "--scenario",
                scenario,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            line = srv.stdout.readline()
            port = int(line.split("PORT=")[1].split()[0])
            env = os.environ.copy()
            env["XDG_DATA_HOME"] = str(xdg)
            env["UPLOOK_ACCOUNT_PORT"] = str(port)
            env["UPLOOK_RECORD_FAKE_ONCE"] = "1"
            if host_ip is not None:
                env["HOST_LAN_IP"] = host_ip
            res = subprocess.run(
                [str(UPLOOK), "--record"],
                env=env,
                capture_output=True,
                text=True,
                timeout=30,
            )
            stats = get_stats(port)
            assert res.returncode == 0, f"{name}: recorder exited {res.returncode}\n{res.stderr}"
            assert stats["getPing1009"] == 0, f"{name}: get_ping 1009 sent!"
            rules_json = json.loads((data_dir / "rules.json").read_text())
            own = rules_json["dishes"][DISH]["ownership"].get(target_key, {})
            if expect_waiting:
                assert own.get("waitingReconnect") is True, f"{name}: expected waitingReconnect=True, got {own}"
            else:
                assert bool(own.get("rulePaused")) == expect_paused, (
                    f"{name}: expected rulePaused={expect_paused}, got {own}"
                )
                if not expect_paused:
                    err = (own.get("lastError") or "").lower()
                    assert "refused to pause" in err, f"{name}: expected host-protection refusal, got {own}"
            print(
                f"pass: real --record {name} "
                f"(configReads={stats['routerGetConfig']}, writes={stats['routerSetConfig']}, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_host_picked_manual_pause():
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-p4-host-picked-") as tmp:
        srv = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "tools" / "fake-starlink.py"),
                "--port",
                "0",
                "--scenario",
                "router-writes",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            line = srv.stdout.readline()
            port = int(line.split("PORT=")[1].split()[0])
            env = os.environ.copy()
            env.update(
                {
                    "UPLOOK_PREVIEW_MODE": "part4-host-picked",
                    "HOST_LAN_IP": "192.168.99.99",
                    "UPLOOK_PREVIEW_STORE_DIR": tmp,
                }
            )
            res = subprocess.run(
                ["xvfb-run", "-a", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            stats = get_stats(port)
            if res.returncode != 0:
                print(f"FAIL part4-host-picked:\n{res.stdout}\n{res.stderr}")
                sys.exit(res.returncode)
            assert stats["getPing1009"] == 0
            assert stats["routerSetConfig"] == 1
            print(
                f"pass: part4-host-picked manual pause "
                f"(configReads={stats['routerGetConfig']}, writes={stats['routerSetConfig']}, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_real_recorder_starlink_app_unpause():
    """Item 1: real `uplook --record` with real protobuf replies (field 42 omitted when unblocked)."""
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-rec-app-unpause-") as tmp:
        xdg = Path(tmp)
        data_dir = xdg / "uplook"
        data_dir.mkdir(mode=0o700)
        seed_rule(data_dir, "102", 102, "Porch Lamp", "AA:BB:CC:00:00:02")

        srv = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "tools" / "fake-starlink.py"),
                "--port",
                "0",
                "--scenario",
                "router-writes",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            line = srv.stdout.readline()
            port = int(line.split("PORT=")[1].split()[0])
            env = os.environ.copy()
            env["XDG_DATA_HOME"] = str(xdg)
            env["UPLOOK_ACCOUNT_PORT"] = str(port)
            env["UPLOOK_RECORD_FAKE_ONCE"] = "1"
            env["HOST_LAN_IP"] = "192.168.1.41"

            # 1) Paused in Starlink app -> recorder sets byHand=true.
            urllib.request.urlopen(f"http://127.0.0.1:{port}/__block/102/1", timeout=5).read()
            res = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            assert res.returncode == 0, res.stderr
            rj = json.loads((data_dir / "rules.json").read_text())
            assert rj["dishes"][DISH]["ownership"]["102"]["byHand"] is True, rj

            # 2) Unpaused in Starlink app (protobuf omits field 42!) -> clears byHand & sets overridden=true.
            urllib.request.urlopen(f"http://127.0.0.1:{port}/__block/102/0", timeout=5).read()
            res = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            assert res.returncode == 0, res.stderr
            rj = json.loads((data_dir / "rules.json").read_text())
            own = rj["dishes"][DISH]["ownership"]["102"]
            pause = rj["dishes"][DISH]["pauses"].get("102", {})
            stats = get_stats(port)
            assert own["byHand"] is False, f"byHand did not clear on omitted blocked field: {own}"
            assert pause.get("overridden") is True, f"expected overridden=True: {pause}"
            assert stats["getPing1009"] == 0
            assert stats["routerSetConfig"] == 0, f"expected 0 writes, got {stats['routerSetConfig']}"
            print(
                f"pass: real --record starlink-app-byhand-pause-unpause "
                f"(configReads={stats['routerGetConfig']}, writes={stats['routerSetConfig']}, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_real_recorder_rule_unpause_in_app():
    """Item 1 & 2: rule pauses 102, user unpauses in Starlink app (omitted blocked field), Uplook clears rulePaused and marks overridden."""
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-rec-rule-unpause-") as tmp:
        xdg = Path(tmp)
        data_dir = xdg / "uplook"
        data_dir.mkdir(mode=0o700)
        seed_rule(data_dir, "102", 102, "Porch Lamp", "AA:BB:CC:00:00:02")

        srv = subprocess.Popen(
            [
                sys.executable,
                str(ROOT / "tools" / "fake-starlink.py"),
                "--port",
                "0",
                "--scenario",
                "router-writes",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            line = srv.stdout.readline()
            port = int(line.split("PORT=")[1].split()[0])
            env = os.environ.copy()
            env["XDG_DATA_HOME"] = str(xdg)
            env["UPLOOK_ACCOUNT_PORT"] = str(port)
            env["UPLOOK_RECORD_FAKE_ONCE"] = "1"
            env["HOST_LAN_IP"] = "192.168.1.41"

            # 1) Rule pauses 102.
            res = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            assert res.returncode == 0, res.stderr
            rj = json.loads((data_dir / "rules.json").read_text())
            assert rj["dishes"][DISH]["ownership"]["102"]["rulePaused"] is True, rj

            # 2) User unpauses 102 in Starlink app (protobuf omits field 42!).
            urllib.request.urlopen(f"http://127.0.0.1:{port}/__block/102/0", timeout=5).read()
            res = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            assert res.returncode == 0, res.stderr
            rj = json.loads((data_dir / "rules.json").read_text())
            own = rj["dishes"][DISH]["ownership"]["102"]
            pause = rj["dishes"][DISH]["pauses"].get("102", {})
            stats = get_stats(port)
            assert own["rulePaused"] is False, f"rulePaused did not clear: {own}"
            assert pause.get("overridden") is True, f"expected overridden=True: {pause}"
            assert stats["getPing1009"] == 0
            assert stats["routerSetConfig"] == 1, f"expected 1 write (initial pause only), got {stats['routerSetConfig']}"
            print(
                f"pass: real --record rule-paused-then-unpaused-in-app "
                f"(configReads={stats['routerGetConfig']}, writes={stats['routerSetConfig']}, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def main():
    # Direct rules engine + fake router cases
    run_case("pause-stops-after-3", "write-refused", expected_writes=3)
    run_case("release-retries-forever", "write-refused-paused", expected_writes=4)
    run_case("release-reads-real-state-first", "router-writes", expected_writes=0)
    run_case("missing-list-during-release", "write-empty-unnamed", expected_writes=0)
    run_case("unreachable-no-count", "write-dish-offline", expected_writes=0)
    run_case("in-doubt-backoff-5m", "write-dish-offline", expected_writes=0)
    run_case("crash-recovery", "router-writes", expected_writes=0)
    run_case("starlink-app-pause-unpause", "router-writes", expected_writes=0)
    run_case("keep-paused-handover", "router-writes", expected_writes=1)
    run_case("overlap-and-hand-pause", "router-writes", expected_writes=2)
    run_case("prefs-pick-before-update", "router-writes", expected_writes=0)
    run_case("host-picked-disconnected", "router-writes", expected_writes=0)
    run_case("countdown-sleep-offline", "router-writes", expected_writes=1)
    run_case("batch-release-failure", "write-refused-paused", expected_writes=1)
    run_case("group-controls-and-offline-edit", "router-writes", expected_writes=0)
    run_case("wording-checks", "router-writes", expected_writes=0)

    # Real `uplook --record` end-to-end against fake-starlink.py
    run_real_recorder_starlink_app_unpause()
    run_real_recorder_rule_unpause_in_app()
    run_real_recorder_case(
        "detected-not-picked-protects-self",
        "router-writes",
        host_ip="192.168.1.41",
        prefs_host=None,
        target_key="101",
        target_id=101,
        target_label="Desk Laptop",
        target_mac="AA:BB:CC:00:00:01",
        expect_paused=False,
    )
    run_real_recorder_case(
        "wrong-pick-still-protects-detected",
        "router-writes",
        host_ip="192.168.1.41",
        prefs_host="103",
        target_key="101",
        target_id=101,
        target_label="Desk Laptop",
        target_mac="AA:BB:CC:00:00:01",
        expect_paused=False,
    )
    run_real_recorder_case(
        "prefs-pick-before-update-protects-pick",
        "router-writes",
        host_ip="192.168.99.99",
        prefs_host="102",
        target_key="102",
        target_id=102,
        target_label="Porch Lamp",
        target_mac="AA:BB:CC:00:00:02",
        expect_paused=False,
    )
    run_real_recorder_case(
        "disconnected-device-waits",
        "router-writes",
        host_ip="192.168.1.41",
        prefs_host=None,
        target_key="999",
        target_id=999,
        target_label="Away Tablet",
        target_mac="AA:BB:CC:00:09:99",
        expect_paused=False,
        expect_waiting=True,
    )

    run_host_picked_manual_pause()
    print("ALL PART 4 FAKE-ROUTER TESTS PASSED")


if __name__ == "__main__":
    main()
