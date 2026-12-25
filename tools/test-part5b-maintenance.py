#!/usr/bin/env python3
"""Part 5B maintenance & debug data tests against tools/fake-starlink.py using the
real `uplook` app and real `uplook --record`. Verifies exact requests, at most one
write per click, account-refusal wording, lost/expired handling, router-write.lock
contention, 10-minute reboot alert suppression, dish-switch confirm closing, and
debug data redaction with getPing1009=0 everywhere."""

import fcntl
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UPLOOK = ROOT / "target" / "debug" / "uplook"
DISH = "ut-fake-001"
ROUTER = "Router-fake-001"


def start_server(scenario: str = "normal"):
    srv = subprocess.Popen(
        [sys.executable, str(ROOT / "tools" / "fake-starlink.py"), "--port", "0", "--scenario", scenario],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    port = int(srv.stdout.readline().split("PORT=")[1].split()[0])
    return srv, port


def get_json(port: int, path: str):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=5) as r:
        return json.loads(r.read().decode())


def read_notices(path: Path):
    if not path.exists():
        return []
    return [json.loads(l) for l in path.read_text().splitlines() if l.strip()]


def run_maint(name: str, action: str, mode: str, expect_banner: str, expect_field: str, expect_count: int = 1, expect_target: str = DISH, expect_unstow=None):
    srv, port = start_server("normal")
    try:
        get_json(port, "/__set_motors/yes")
        if action == "unstow":
            get_json(port, "/__set_stowed/1")
        if mode != "normal":
            get_json(port, f"/__maint_mode/{mode}")
        with tempfile.TemporaryDirectory(prefix=f"uplook-p5b-{name}-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "part5b-maint",
                "UPLOOK_P5B_ACTION": action,
                "UPLOOK_P5B_ROUTER": ROUTER,
                "UPLOOK_PREVIEW_STORE_DIR": tmp,
                "XDG_DATA_HOME": tmp,
                "LIBGL_ALWAYS_SOFTWARE": "1",
            })
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, f"FAIL {name}: {res.stderr}"
            banner = ""
            for line in res.stdout.splitlines():
                if line.startswith("P5B_BANNER="):
                    banner = line.removeprefix("P5B_BANNER=")
            assert banner.startswith("Home:"), f"{name}: expected dish name in '{banner}'"
            assert expect_banner in banner, f"{name}: expected '{expect_banner}' in '{banner}'"
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0, stats
            assert stats[expect_field] == expect_count, f"{name}: {stats}"
            if expect_count == 1:
                entry = stats["maintHistory"][0]
                assert entry["target"] == expect_target, entry
                if expect_unstow is not None:
                    assert entry["unstow"] is expect_unstow, entry
            print(f"pass: {name} (banner='{banner}', {expect_field}={expect_count}, getPing1009=0)")
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_dish_switch_closes_maint_confirm():
    srv, port = start_server("write-two-dishes")
    try:
        get_json(port, "/__set_motors/yes")
        with tempfile.TemporaryDirectory(prefix="uplook-p5b-sw-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "part5b-dish-switch",
                "UPLOOK_PREVIEW_STORE_DIR": tmp,
                "XDG_DATA_HOME": tmp,
                "LIBGL_ALWAYS_SOFTWARE": "1",
            })
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            assert "P5B_CONFIRM_BEFORE=true" in res.stdout, res.stdout
            assert "P5B_CONFIRM_AFTER=false" in res.stdout, res.stdout
            stats = get_json(port, "/__stats")
            assert stats["stowCalls"] == 0 and stats["rebootCalls"] == 0 and stats["clearMapCalls"] == 0
            assert stats["getPing1009"] == 0
            print("pass: dish-switch closes maintenance confirm (writes=0, getPing1009=0)")
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_debug_data_redaction():
    srv, port = start_server("normal")
    try:
        with tempfile.TemporaryDirectory(prefix="uplook-p5b-dbg-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "part5b-maint",
                "UPLOOK_P5B_ACTION": "debug",
                "UPLOOK_PREVIEW_STORE_DIR": tmp,
                "XDG_DATA_HOME": tmp,
                "LIBGL_ALWAYS_SOFTWARE": "1",
            })
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            raw = ""
            for line in res.stdout.splitlines():
                if line.startswith("P5B_DEBUG_JSON="):
                    raw = line.removeprefix("P5B_DEBUG_JSON=")
            assert raw, res.stdout
            # Must NOT contain device IDs, router IDs, cookies, or MACs.
            for forbidden in (DISH, ROUTER, "fake-local", "AA:BB:CC", "Starlink.Com.Sso"):
                assert forbidden not in raw, f"LEAKED '{forbidden}' in debug JSON: {raw}"
            parsed = json.loads(raw)
            assert parsed["app"] == "Uplook"
            assert "dishStatus" in parsed and "dishConfig" in parsed
            assert "activeDishAlerts" in parsed
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            assert stats["rebootCalls"] == 0 and stats["stowCalls"] == 0 and stats["clearMapCalls"] == 0
            print("pass: debug-data-redaction (no IDs/MACs/login leaked, writes=0, getPing1009=0)")
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_reboot_grace_suppression():
    """Verify pending-reboots.json suppresses alerts inside 10 min and clears on return."""
    with tempfile.TemporaryDirectory(prefix="uplook-p5b-rb-") as tmp:
        data_dir = Path(tmp) / "uplook"
        data_dir.mkdir(parents=True, exist_ok=True)
        notify_log = Path(tmp) / "notices.jsonl"
        now_ms = int(datetime.now(timezone.utc).timestamp() * 1000)
        # Seed a pending reboot started right now.
        (data_dir / "pending-reboots.json").write_text(json.dumps({
            "dishes": {DISH: {"startedMs": now_ms, "baselineUptimeS": 54321}}
        }))
        srv, port = start_server("dish-off-quiet-return")
        try:
            # Put dish offline; run app inside 10-min grace -> unreachable must NOT trigger!
            get_json(port, "/__phase/offline")
            # Run recorder 3 min later (still in grace) -> 0 notices.
            rec_env = os.environ.copy()
            rec_env.update({
                "XDG_DATA_HOME": tmp,
                "UPLOOK_RECORD_FAKE_ONCE": "1",
                "UPLOOK_ACCOUNT_PORT": str(port),
                "UPLOOK_NOTIFY_LOG": str(notify_log),
                "UPLOOK_FAKE_NOW_MS": str(now_ms + 3 * 60_000),
            })
            subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert len(read_notices(notify_log)) == 0, "must suppress offline alert during 10-min reboot grace"
            # Bring dish back online 2 min later -> recorder clears pending-reboots.json!
            get_json(port, "/__phase/online")
            rec_env["UPLOOK_FAKE_NOW_MS"] = str(now_ms + 2 * 60_000)
            r2 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r2.returncode == 0, r2.stderr
            pending = json.loads((data_dir / "pending-reboots.json").read_text())
            assert DISH not in pending.get("dishes", {}), f"expected pending reboot cleared, got {pending}"
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            print("pass: reboot-grace-suppression (suppressed in 10m window, cleared on return, getPing1009=0)")
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def test_router_reboot_respects_lock():
    """Verify router reboot acquires router-write.lock (waits until released, sends once)."""
    srv, port = start_server("normal")
    try:
        with tempfile.TemporaryDirectory(prefix="uplook-p5b-lock-") as tmp:
            data_dir = Path(tmp) / "uplook"
            data_dir.mkdir(parents=True, exist_ok=True)
            lock_file = data_dir / "router-write.lock"
            fd = open(lock_file, "w+")
            fcntl.flock(fd.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            try:
                env = os.environ.copy()
                env.update({
                    "UPLOOK_PREVIEW_MODE": "part5b-maint",
                    "UPLOOK_P5B_ACTION": "reboot_router",
                    "UPLOOK_P5B_ROUTER": ROUTER,
                    "UPLOOK_PREVIEW_STORE_DIR": str(data_dir),
                    "XDG_DATA_HOME": tmp,
                    "LIBGL_ALWAYS_SOFTWARE": "1",
                })
                proc = subprocess.Popen(
                    ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                    env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                )
                time.sleep(1.5)
                # While lock is held, NO reboot may have been sent yet!
                stats_mid = get_json(port, "/__stats")
                assert stats_mid["rebootCalls"] == 0, f"reboot bypassed router-write.lock! {stats_mid}"
                # Release lock and verify it sends exactly once.
                fcntl.flock(fd.fileno(), fcntl.LOCK_UN)
                out, err = proc.communicate(timeout=30)
                assert proc.returncode == 0, err
                assert "Home: Router reboot sent" in out, out
                stats = get_json(port, "/__stats")
                assert stats["rebootCalls"] == 1, stats
                assert stats["maintHistory"][0]["target"] == ROUTER
                assert stats["getPing1009"] == 0
                print("pass: router-reboot-respects-lock (blocked while held, sent once on release, getPing1009=0)")
            finally:
                fd.close()
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def main():
    run_maint("reboot-dish-ok", "reboot_dish", "normal", "Reboot sent", "rebootCalls")
    run_maint("reboot-dish-refused", "reboot_dish", "refused", "Starlink doesn't allow this through your account.", "rebootCalls")
    run_maint("reboot-dish-lost", "reboot_dish", "lost", "couldn't confirm this", "rebootCalls")
    run_maint("reboot-dish-status14", "reboot_dish", "status14", "couldn't confirm this", "rebootCalls")
    run_maint("reboot-dish-http504", "reboot_dish", "http-504", "couldn't confirm this", "rebootCalls")
    run_maint("reboot-dish-expired", "reboot_dish", "expired-after-send", "may have been sent", "rebootCalls")
    run_maint("clear-map-ok", "clear_map", "normal", "Obstruction map reset", "clearMapCalls")
    run_maint("clear-map-refused", "clear_map", "refused", "Starlink doesn't allow this through your account.", "clearMapCalls")
    run_maint("stow-ok", "stow", "normal", "Stow sent", "stowCalls", expect_unstow=False)
    run_maint("unstow-ok", "unstow", "normal", "Unstow sent", "stowCalls", expect_unstow=True)
    run_maint("stow-refused", "stow", "refused", "Starlink doesn't allow this through your account.", "stowCalls")
    run_maint("reboot-router-ok", "reboot_router", "normal", "Router reboot sent", "rebootCalls", expect_target=ROUTER)
    run_maint("reboot-router-refused", "reboot_router", "refused", "Starlink doesn't allow this through your account.", "rebootCalls", expect_target=ROUTER)
    test_dish_switch_closes_maint_confirm()
    test_debug_data_redaction()
    test_reboot_grace_suppression()
    test_router_reboot_respects_lock()
    print("ALL PART 5B MAINTENANCE TESTS PASSED")


if __name__ == "__main__":
    main()
