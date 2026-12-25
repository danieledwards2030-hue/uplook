#!/usr/bin/env python3
"""Runs all Part 4 fake-router tests covering items 1–16."""

import json
import os
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HARNESS = ROOT / "target" / "debug" / "examples" / "part4_rules_test"
UPLOOK = ROOT / "target" / "debug" / "uplook"


def get_stats(port: int):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/__stats", timeout=5) as r:
        return json.loads(r.read().decode())


def run_case(case: str, scenario: str, expected_writes: int = None):
    assert HARNESS.exists(), f"missing {HARNESS}; run cargo build -p uplook-recorder --example part4_rules_test"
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
            print(f"{res.stdout.strip()} (writes={stats['routerSetConfig']}, getPing1009=0)")
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_host_picked_manual_pause():
    assert UPLOOK.exists(), f"missing {UPLOOK}; run cargo build -p uplook"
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
                    # Intentionally no UPLOOK_HOST_IP so nothing is auto-detected.
                    "UPLOOK_HOST_IP": "192.168.99.99",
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
            assert stats["getPing1009"] == 0, "part4-host-picked: get_ping 1009 sent!"
            assert stats["routerSetConfig"] == 1, f"expected 1 write, got {stats['routerSetConfig']}"
            print(f"pass: part4-host-picked manual pause (writes=1, getPing1009=0)")
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def main():
    run_case("pause-stops-after-3", "write-refused", expected_writes=3)
    run_case("release-retries-forever", "write-refused-paused", expected_writes=4)
    run_case("release-reads-real-state-first", "router-writes", expected_writes=0)
    run_case("unreachable-no-count", "write-dish-offline", expected_writes=0)
    run_case("crash-recovery", "router-writes", expected_writes=0)
    run_case("overlap-and-hand-pause", "router-writes", expected_writes=2)
    run_case("host-picked-disconnected", "router-writes", expected_writes=0)
    run_case("countdown-sleep-offline", "router-writes", expected_writes=1)
    run_case("batch-release-failure", "write-refused-paused", expected_writes=1)
    run_case("wording-checks", "router-writes", expected_writes=0)
    run_host_picked_manual_pause()
    print("ALL PART 4 FAKE-ROUTER TESTS PASSED")


if __name__ == "__main__":
    main()
