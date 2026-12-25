#!/usr/bin/env python3
"""Runs all Part 5A dish-settings fake-Starlink tests (direct Account calls,
real `uplook` app via xvfb-run, and real `uplook --record`) and verifies exact
wire fields, write counts, unchanged settings, notification counts, and
`getPing1009=0`."""

import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HARNESS = ROOT / "target" / "debug" / "examples" / "part5a_dish_settings_test"
UPLOOK = ROOT / "target" / "debug" / "uplook"
DISH = "ut-fake-001"


def start_server(scenario: str = "normal"):
    srv = subprocess.Popen(
        [sys.executable, str(ROOT / "tools" / "fake-starlink.py"), "--port", "0", "--scenario", scenario],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    line = srv.stdout.readline()
    port = int(line.split("PORT=")[1].split()[0])
    return srv, port


def get_json(port: int, path: str):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=5) as r:
        return json.loads(r.read().decode())


def read_notices(log_path: Path):
    if not log_path.exists():
        return []
    lines = [l.strip() for l in log_path.read_text().splitlines() if l.strip()]
    return [json.loads(l) for l in lines]


def run_harness(case: str, mode: str = "normal", initial_cfg=None, check=None):
    assert HARNESS.exists(), f"missing {HARNESS}"
    srv, port = start_server("normal")
    try:
        if mode != "normal":
            get_json(port, f"/__dish_cfg_mode/{mode}")
        if initial_cfg:
            for k, v in initial_cfg.items():
                get_json(port, f"/__set_dish_cfg/{DISH}/{k}/{v}")
        res = subprocess.run([str(HARNESS), str(port), case], capture_output=True, text=True, timeout=30)
        if res.returncode != 0:
            raise AssertionError(f"FAIL {case}:\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}")
        stats = get_json(port, "/__stats")
        assert stats["getPing1009"] == 0, f"FORBIDDEN get_ping 1009 sent in {case}"
        if check:
            check(stats)
        print(
            f"pass: {case} (dishGetConfig={stats['dishGetConfig']}, "
            f"dishSetConfig={stats['dishSetConfig']}, getPing1009=0)"
        )
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def run_real_app_write(
    name: str,
    mode: str,
    change: str,
    expect_banner: str,
    expect_writes: int,
    expect_fields: set,
    expect_snow: int = None,
    expect_sleep: bool = None,
    expect_hour: int = None,
    expect_defer: bool = None,
):
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix=f"uplook-p5a-{name}-") as tmp:
        srv, port = start_server("normal")
        try:
            if mode != "normal":
                get_json(port, f"/__dish_cfg_mode/{mode}")
            env = os.environ.copy()
            env["UPLOOK_PREVIEW_MODE"] = "part5a-dish-settings-write"
            env["UPLOOK_P5A_CHANGE"] = change
            env["UPLOOK_PREVIEW_STORE_DIR"] = tmp
            env["XDG_DATA_HOME"] = tmp
            env["LIBGL_ALWAYS_SOFTWARE"] = "1"
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, f"FAIL app {name}:\n{res.stderr}"
            out = res.stdout
            banner = ""
            for line in out.splitlines():
                if line.startswith("P5A_BANNER="):
                    banner = line.removeprefix("P5A_BANNER=")
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            assert stats["dishSetConfig"] == expect_writes, (
                f"{name}: expected {expect_writes} writes, got {stats['dishSetConfig']} (out={out})"
            )
            assert expect_banner in banner, f"{name}: expected '{expect_banner}' in banner '{banner}'"
            if expect_writes == 1:
                sent = stats["dishWriteHistory"][0]["sent"]
                assert set(sent.keys()) == expect_fields, f"{name}: unexpected fields sent: {sent}"
            cfg = stats["dishConfigs"][DISH]
            if expect_snow is not None:
                assert cfg["snowMeltMode"] == expect_snow, cfg
            if expect_sleep is not None:
                assert cfg["powerSaveMode"] is expect_sleep, cfg
            if expect_hour is not None:
                assert cfg["swupdateRebootHour"] == expect_hour, cfg
            if expect_defer is not None:
                assert cfg["swupdateThreeDayDeferralEnabled"] is expect_defer, cfg
            print(
                f"pass: real app {name} (dishGetConfig={stats['dishGetConfig']}, "
                f"dishSetConfig={stats['dishSetConfig']}, banner='{banner}', getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_real_app_dish_switch():
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-p5a-switch-") as tmp:
        srv, port = start_server("write-two-dishes")
        try:
            env = os.environ.copy()
            env["UPLOOK_PREVIEW_MODE"] = "part5a-dish-switch"
            env["UPLOOK_PREVIEW_STORE_DIR"] = tmp
            env["XDG_DATA_HOME"] = tmp
            env["LIBGL_ALWAYS_SOFTWARE"] = "1"
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            out = res.stdout
            stats = get_json(port, "/__stats")
            assert "P5A_CONFIRM_BEFORE_SWITCH=true" in out, out
            assert "P5A_CONFIRM_AFTER_SWITCH=false" in out, out
            assert stats["dishSetConfig"] == 0, stats
            assert stats["getPing1009"] == 0
            print(
                f"pass: real app dish-switch closes confirm (dishGetConfig={stats['dishGetConfig']}, "
                f"dishSetConfig=0, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_real_app_leave_mid_change():
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-p5a-leave-") as tmp:
        srv, port = start_server("normal")
        try:
            get_json(port, "/__dish_cfg_mode/slow-save")
            env = os.environ.copy()
            env["UPLOOK_PREVIEW_MODE"] = "part5a-leave-mid-change"
            env["UPLOOK_PREVIEW_STORE_DIR"] = tmp
            env["XDG_DATA_HOME"] = tmp
            env["LIBGL_ALWAYS_SOFTWARE"] = "1"
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            out = res.stdout
            stats = get_json(port, "/__stats")
            assert "P5A_WRITING_WHILE_AWAY=true" in out, out
            banner = ""
            for line in out.splitlines():
                if line.startswith("P5A_BANNER="):
                    banner = line.removeprefix("P5A_BANNER=")
            assert banner == "Home: Saved", f"expected 'Home: Saved' on return, got '{banner}'\n{out}"
            assert stats["dishSetConfig"] == 1, stats
            assert stats["dishConfigs"][DISH]["snowMeltMode"] == 1, stats
            assert stats["getPing1009"] == 0
            print(
                f"pass: real app leave-mid-change (dishGetConfig={stats['dishGetConfig']}, "
                f"dishSetConfig=1, banner='{banner}', getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_real_app_same_time_error():
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-p5a-sametime-") as tmp:
        srv, port = start_server("normal")
        try:
            env = os.environ.copy()
            env["UPLOOK_PREVIEW_MODE"] = "part5a-dish-settings-ui"
            env["UPLOOK_PREVIEW_STORE_DIR"] = tmp
            env["XDG_DATA_HOME"] = tmp
            env["LIBGL_ALWAYS_SOFTWARE"] = "1"
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            err = ""
            for line in res.stdout.splitlines():
                if line.startswith("P5A_SAME_TIME_ERR="):
                    err = line.removeprefix("P5A_SAME_TIME_ERR=")
            assert "can't be the same" in err, f"expected same-time error, got '{err}'\n{res.stdout}"
            stats = get_json(port, "/__stats")
            assert stats["dishSetConfig"] == 0, stats
            assert stats["getPing1009"] == 0
            print(f"pass: real app same-time-error (err='{err}', dishSetConfig=0, getPing1009=0)")
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_real_recorder_normal_wake():
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-p5a-wake-") as tmp:
        data_dir = Path(tmp) / "uplook"
        data_dir.mkdir(parents=True, exist_ok=True)
        notify_log = Path(tmp) / "notices.jsonl"
        srv, port = start_server("normal")
        try:
            env = os.environ.copy()
            env["XDG_DATA_HOME"] = tmp
            env["UPLOOK_RECORD_FAKE_ONCE"] = "1"
            env["UPLOOK_ACCOUNT_PORT"] = str(port)
            env["UPLOOK_NOTIFY_LOG"] = str(notify_log)
            # First run establishes baseline (outages_baseline_taken).
            r1 = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            assert r1.returncode == 0, f"recorder run 1 failed: {r1.stderr}"
            # Inject a 6-hour scheduled sleep outage (OUTAGE_SLEEPING = 11, 21600 s).
            get_json(port, "/__add_sleep_outage/21600")
            r2 = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            assert r2.returncode == 0, f"recorder run 2 failed: {r2.stderr}"
            notices = read_notices(notify_log)
            assert len(notices) == 0, f"expected 0 notifications for OUTAGE_SLEEPING, got {notices}"
            # Confirm SLEEPING event WAS saved in history.db for Activity.
            db = sqlite3.connect(data_dir / "history.db")
            rows = db.execute("SELECT cause, duration_ms FROM event").fetchall()
            db.close()
            assert any("SLEEPING" in str(c) and int(round(d)) == 21600000 for c, d in rows), (
                f"expected 6h SLEEPING event in history.db, got {rows}"
            )
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            assert stats["dishSetConfig"] == 0
            print(
                f"pass: real recorder normal-wake-6h (notices=0, saved SLEEPING 21600000ms, "
                f"dishSetConfig=0, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def run_shared_overdue_past_midnight():
    assert UPLOOK.exists(), f"missing {UPLOOK}"
    with tempfile.TemporaryDirectory(prefix="uplook-p5a-overdue-") as tmp:
        data_dir = Path(tmp) / "uplook"
        data_dir.mkdir(parents=True, exist_ok=True)
        notify_log = Path(tmp) / "notices.jsonl"
        # Fixed schedule: 12:00 UTC to 18:00 UTC (360 min).
        base = datetime(2026, 12, 25, 0, 0, 0, tzinfo=timezone.utc)
        base_ms = int(base.timestamp() * 1000)
        reported_ms = base_ms + (11 * 60 + 55) * 60_000  # 11:55 UTC (before sleep)
        read_cfg_ms = base_ms + (10 * 60) * 60_000
        overdue_1816_ms = base_ms + (18 * 60 + 16) * 60_000  # 16 min after wake
        past_midnight_ms = base_ms + (24 * 60 + 5) * 60_000  # 2026-12-26 00:05 UTC

        cfg_file = {
            "dishes": {
                DISH: {
                    "readMs": read_cfg_ms,
                    "config": {
                        "snowMeltMode": "AUTO",
                        "powerSaveMode": True,
                        "powerSaveStartMinutes": 12 * 60,
                        "powerSaveDurationMinutes": 360,
                        "swupdateRebootHour": 3,
                        "swupdateThreeDayDeferralEnabled": False,
                    },
                }
            }
        }
        (data_dir / "dish-configs.json").write_text(json.dumps(cfg_file))

        srv, port = start_server("dish-off-quiet-return")
        try:
            get_json(port, f"/__set_reported_ms/{reported_ms}")
            get_json(port, "/__phase/offline")
            env = os.environ.copy()
            env["XDG_DATA_HOME"] = tmp
            env["UPLOOK_RECORD_FAKE_ONCE"] = "1"
            env["UPLOOK_ACCOUNT_PORT"] = str(port)
            env["UPLOOK_NOTIFY_LOG"] = str(notify_log)

            # 1) Recorder at 18:16 UTC (16 min past wake) -> 1 notice.
            env["UPLOOK_FAKE_NOW_MS"] = str(overdue_1816_ms)
            r1 = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            # Dish is offline/quiet so read() returns Err(1) intentionally; check notice count.
            assert r1.returncode in (0, 1), r1.stderr
            n1 = read_notices(notify_log)
            assert len(n1) == 1, f"expected 1 notice at 18:16 UTC, got {n1}"

            # 2) Recorder again past midnight UTC (2026-12-26 00:05 UTC) -> STILL 1 notice total!
            env["UPLOOK_FAKE_NOW_MS"] = str(past_midnight_ms)
            r2 = subprocess.run([str(UPLOOK), "--record"], env=env, capture_output=True, text=True, timeout=30)
            assert r2.returncode in (0, 1), r2.stderr
            n2 = read_notices(notify_log)
            assert len(n2) == 1, f"expected still 1 notice past midnight UTC, got {n2}"

            # 3) Real app sharing the same history.db and UPLOOK_NOTIFY_LOG against refusing dish -> STILL 1 notice total!
            # Clear the fixed recorder timestamp so the app (using real wall-clock time) sees a recent offline dish (unreachable=true),
            # not a hours-old quiet dish, regardless of what time/date this test runs.
            get_json(port, "/__set_reported_ms/clear")
            app_env = os.environ.copy()
            app_env["XDG_DATA_HOME"] = tmp
            app_env["UPLOOK_PREVIEW_MODE"] = "part5a-overdue-app"
            app_env["UPLOOK_PREVIEW_STORE_DIR"] = str(data_dir)
            app_env["UPLOOK_NOTIFY_LOG"] = str(notify_log)
            app_env["LIBGL_ALWAYS_SOFTWARE"] = "1"
            r3 = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=app_env, capture_output=True, text=True, timeout=60,
            )
            assert r3.returncode == 0, r3.stderr
            assert "P5A_OVERDUE_APP unreachable=true" in r3.stdout, r3.stdout
            n3 = read_notices(notify_log)
            assert len(n3) == 1, f"expected exactly 1 shared notice across recorder + app, got {n3}"

            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            assert stats["dishSetConfig"] == 0
            print(
                f"pass: shared overdue past-midnight (recorder1=1, recorder_past_midnight=1, "
                f"real_app_total=1, dishSetConfig=0, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def main():
    def check_snow_writes(s):
        assert s["dishSetConfig"] == 3
        expected = [
            {"snowMeltMode": 1, "applySnowMeltMode": True},
            {"snowMeltMode": 2, "applySnowMeltMode": True},
            {"applySnowMeltMode": True},  # proto3 omits default 0 (AUTO) on the wire
        ]
        got = [w["sent"] for w in s["dishWriteHistory"]]
        assert got == expected, f"unexpected snow melt writes: {got}"
        cfg = s["dishConfigs"][DISH]
        assert cfg["powerSaveMode"] is False and cfg["swupdateRebootHour"] == 3 and cfg["swupdateThreeDayDeferralEnabled"] is False

    def check_sleep_midnight(s):
        assert s["dishSetConfig"] == 1
        sent = s["dishWriteHistory"][0]["sent"]
        # start=0 omitted by proto3, applyPowerSaveStartMinutes MUST be true!
        assert sent == {
            "powerSaveMode": True,
            "applyPowerSaveMode": True,
            "applyPowerSaveStartMinutes": True,
            "powerSaveDurationMinutes": 360,
            "applyPowerSaveDurationMinutes": True,
        }, f"unexpected sleep write: {sent}"
        cfg = s["dishConfigs"][DISH]
        assert cfg["snowMeltMode"] == 0 and cfg["swupdateRebootHour"] == 3

    def check_updates(s):
        assert s["dishSetConfig"] == 6
        hours = [w["sent"] for w in s["dishWriteHistory"][:4]]
        assert hours == [
            {"swupdateRebootHour": 3, "applySwupdateRebootHour": True},
            {"swupdateRebootHour": 9, "applySwupdateRebootHour": True},
            {"swupdateRebootHour": 15, "applySwupdateRebootHour": True},
            {"swupdateRebootHour": 21, "applySwupdateRebootHour": True},
        ], hours
        defers = [w["sent"] for w in s["dishWriteHistory"][4:]]
        assert defers == [
            {"swupdateThreeDayDeferralEnabled": True, "applySwupdateThreeDayDeferralEnabled": True},
            {"applySwupdateThreeDayDeferralEnabled": True},
        ], defers

    run_harness("snow-melt-writes", check=check_snow_writes)
    run_harness("sleep-validation-and-midnight-utc", check=check_sleep_midnight)
    run_harness("sleep-crossing-midnight-and-dst")
    run_harness("update-window-and-deferral", check=check_updates)
    run_harness("sleeping-outage-format")
    run_harness(
        "omitted-defaults",
        initial_cfg={
            "snowMeltMode": 0,
            "powerSaveMode": 0,
            "powerSaveStartMinutes": 0,
            "powerSaveDurationMinutes": 0,
            "swupdateRebootHour": 0,
            "swupdateThreeDayDeferralEnabled": 0,
        },
    )
    run_harness("refused", mode="refused", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("no-effect", mode="no-effect", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("lost-applied", mode="lost-applied", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("lost-not-applied", mode="lost-not-applied", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("http-504-applied", mode="http-504-applied", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("status4-applied", mode="status4-applied", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("status14-not-applied", mode="status14-not-applied", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("unreadable-applied", mode="unreadable-applied", check=lambda s: s["dishSetConfig"] == 1)
    run_harness("offline", mode="offline", check=lambda s: s["dishSetConfig"] == 1)

    # Real app end-to-end tests
    run_real_app_write(
        "snow-melt-saved", "normal", "snow_on", "Saved", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=1, expect_sleep=False, expect_hour=3, expect_defer=False,
    )
    run_real_app_write(
        "sleep-midnight-utc-saved", "normal", "sleep_midnight", "Saved", 1,
        {"powerSaveMode", "applyPowerSaveMode", "applyPowerSaveStartMinutes", "powerSaveDurationMinutes", "applyPowerSaveDurationMinutes"},
        expect_snow=0, expect_sleep=True, expect_hour=3, expect_defer=False,
    )
    run_real_app_write(
        "update-window-saved", "normal", "update_9", "Saved", 1,
        {"swupdateRebootHour", "applySwupdateRebootHour"},
        expect_snow=0, expect_sleep=False, expect_hour=9, expect_defer=False,
    )
    run_real_app_write(
        "update-defer-saved", "normal", "defer_on", "Saved", 1,
        {"swupdateThreeDayDeferralEnabled", "applySwupdateThreeDayDeferralEnabled"},
        expect_snow=0, expect_sleep=False, expect_hour=3, expect_defer=True,
    )
    run_real_app_write(
        "refused", "refused", "snow_on", "Your dish refused this change.", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=0,
    )
    run_real_app_write(
        "no-effect", "no-effect", "snow_on", "still shows the previous setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=0,
    )
    run_real_app_write(
        "lost-applied", "lost-applied", "snow_on", "Checking afterward shows the new setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=1,
    )
    run_real_app_write(
        "lost-not-applied", "lost-not-applied", "snow_on", "previous setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=0,
    )
    run_real_app_write(
        "http-504-applied", "http-504-applied", "snow_on", "Checking afterward shows the new setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=1,
    )
    run_real_app_write(
        "http-504-not-applied", "http-504-not-applied", "snow_on", "previous setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=0,
    )
    run_real_app_write(
        "status4-applied", "status4-applied", "snow_on", "Checking afterward shows the new setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=1,
    )
    run_real_app_write(
        "status4-not-applied", "status4-not-applied", "snow_on", "previous setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=0,
    )
    run_real_app_write(
        "status14-applied", "status14-applied", "snow_on", "Checking afterward shows the new setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=1,
    )
    run_real_app_write(
        "status14-not-applied", "status14-not-applied", "snow_on", "previous setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=0,
    )
    run_real_app_write(
        "unreadable-applied", "unreadable-applied", "snow_on", "Checking afterward shows the new setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=1,
    )
    run_real_app_write(
        "unreadable-not-applied", "unreadable-not-applied", "snow_on", "previous setting", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=0,
    )
    run_real_app_write(
        "expired-after-send", "expired-after-send", "snow_on", "may have been applied", 1,
        {"snowMeltMode", "applySnowMeltMode"},
        expect_snow=1,
    )
    run_real_app_dish_switch()
    run_real_app_leave_mid_change()
    run_real_app_same_time_error()

    # Read failure: Dish settings shows Unknown (P5A_LOADED=false).
    with tempfile.TemporaryDirectory(prefix="uplook-p5a-readfail-") as tmp:
        srv, port = start_server("normal")
        try:
            get_json(port, "/__dish_cfg_mode/read-fail")
            env = os.environ.copy()
            env["UPLOOK_PREVIEW_MODE"] = "part5a-dish-settings-write"
            env["UPLOOK_PREVIEW_STORE_DIR"] = tmp
            env["XDG_DATA_HOME"] = tmp
            env["LIBGL_ALWAYS_SOFTWARE"] = "1"
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            assert "P5A_LOADED=false" in res.stdout, res.stdout
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            print(f"pass: real app read-fail shows Unknown (dishGetConfig={stats['dishGetConfig']}, getPing1009=0)")
        finally:
            srv.terminate()
            srv.wait(timeout=5)

    # Real recorder + shared app/recorder notification tests
    run_real_recorder_normal_wake()
    run_shared_overdue_past_midnight()

    print("ALL PART 5A DISH SETTINGS TESTS PASSED")


if __name__ == "__main__":
    main()
