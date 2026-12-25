#!/usr/bin/env python3
"""Tests all 4 pre-5B fixes against tools/fake-starlink.py using the real app and real recorder."""

import json
import os
import subprocess
import sys
import tempfile
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UPLOOK = ROOT / "target" / "debug" / "uplook"
DISH = "ut-fake-001"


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


def test_reopen_rereads():
    srv, port = start_server("normal")
    try:
        with tempfile.TemporaryDirectory(prefix="uplook-pre5b-reopen-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "pre5b-reopen",
                "UPLOOK_FAKE_PORT": str(port),
                "UPLOOK_PREVIEW_STORE_DIR": tmp,
                "XDG_DATA_HOME": tmp,
                "LIBGL_ALWAYS_SOFTWARE": "1",
            })
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            vals = dict(line.split("=", 1) for line in res.stdout.splitlines() if "=" in line)
            stats = get_json(port, "/__stats")
            assert vals.get("PRE5B_BANNER1") == "Home: Saved", vals
            assert vals.get("PRE5B_SNOW_WHILE_REREAD") == "ALWAYS_ON", f"old value not kept visible while reading: {vals}"
            assert vals.get("PRE5B_SNOW_AFTER_REOPEN") == "ALWAYS_OFF", f"did not pick up external change: {vals}"
            assert vals.get("PRE5B_BANNER2") == "", f"old Saved banner reappeared: {vals}"
            assert stats["dishGetConfig"] == 3, stats
            assert stats["dishSetConfig"] == 1, stats
            assert stats["getPing1009"] == 0, stats
            print(
                f"pass: reopen-rereads (dishGetConfig={stats['dishGetConfig']}, "
                f"dishSetConfig=1, kept_visible=ALWAYS_ON, updated=ALWAYS_OFF, banner2='', getPing1009=0)"
            )
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_answering_during_sleep_schedule():
    srv, port = start_server("normal")
    try:
        with tempfile.TemporaryDirectory(prefix="uplook-pre5b-asleep-") as tmp:
            data_dir = Path(tmp) / "uplook"
            data_dir.mkdir(parents=True, exist_ok=True)
            now = datetime.now(timezone.utc)
            start_min = (now.hour * 60 + now.minute - 60) % 1440
            (data_dir / "dish-configs.json").write_text(json.dumps({
                "dishes": {
                    DISH: {
                        "readMs": int(now.timestamp() * 1000) - 3600_000,
                        "config": {
                            "snowMeltMode": "AUTO",
                            "powerSaveMode": True,
                            "powerSaveStartMinutes": start_min,
                            "powerSaveDurationMinutes": 360,
                            "swupdateRebootHour": 3,
                            "swupdateThreeDayDeferralEnabled": False,
                        },
                    }
                }
            }))
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "pre5b-answering-asleep",
                "UPLOOK_PREVIEW_STORE_DIR": str(data_dir),
                "XDG_DATA_HOME": tmp,
                "LIBGL_ALWAYS_SOFTWARE": "1",
            })
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            assert "PRE5B_ASLEEP_LOADED=true" in res.stdout, res.stdout
            stats = get_json(port, "/__stats")
            assert stats["dishGetConfig"] == 1, stats
            assert stats["dishSetConfig"] == 0, stats
            assert stats["getPing1009"] == 0, stats
            print(
                f"pass: answering-during-sleep-schedule (loaded=true, dishGetConfig={stats['dishGetConfig']}, "
                f"dishSetConfig=0, getPing1009=0)"
            )
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_switch_mid_write_names_dish(mode: str, expect_substr: str):
    srv, port = start_server("write-two-dishes")
    try:
        if mode != "normal":
            get_json(port, f"/__dish_cfg_mode/{mode}")
        with tempfile.TemporaryDirectory(prefix=f"uplook-pre5b-sw-{mode}-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "pre5b-switch-mid-write",
                "UPLOOK_PREVIEW_STORE_DIR": tmp,
                "XDG_DATA_HOME": tmp,
                "LIBGL_ALWAYS_SOFTWARE": "1",
            })
            res = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=env, capture_output=True, text=True, timeout=60,
            )
            assert res.returncode == 0, res.stderr
            banner = ""
            for line in res.stdout.splitlines():
                if line.startswith("PRE5B_SWITCH_BANNER="):
                    banner = line.removeprefix("PRE5B_SWITCH_BANNER=")
            assert banner.startswith("Home:"), f"{mode}: expected dish name 'Home:' in '{banner}'"
            assert any(p in banner for p in expect_substr.split("|")), (
                f"{mode}: expected '{expect_substr}' in '{banner}'"
            )
            stats = get_json(port, "/__stats")
            assert stats["dishSetConfig"] == 1, stats
            assert stats["getPing1009"] == 0, stats
            print(
                f"pass: switch-mid-write-{mode} (banner='{banner}', dishGetConfig={stats['dishGetConfig']}, "
                f"dishSetConfig=1, getPing1009=0)"
            )
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_dish_back_after_sleep_shared():
    with tempfile.TemporaryDirectory(prefix="uplook-pre5b-back-") as tmp:
        data_dir = Path(tmp) / "uplook"
        data_dir.mkdir(parents=True, exist_ok=True)
        notify_log = Path(tmp) / "notices.jsonl"
        base = datetime(2026, 12, 25, 0, 0, 0, tzinfo=timezone.utc)
        base_ms = int(base.timestamp() * 1000)
        reported_before_ms = base_ms + (11 * 60 + 55) * 60_000
        overdue_ms = base_ms + (18 * 60 + 16) * 60_000
        back_ms = base_ms + (18 * 60 + 30) * 60_000

        (data_dir / "dish-configs.json").write_text(json.dumps({
            "dishes": {
                DISH: {
                    "readMs": base_ms + 10 * 3600_000,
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
        }))

        srv, port = start_server("dish-off-quiet-return")
        try:
            get_json(port, f"/__set_reported_ms/{reported_before_ms}")
            get_json(port, "/__phase/offline")
            rec_env = os.environ.copy()
            rec_env.update({
                "XDG_DATA_HOME": tmp,
                "UPLOOK_RECORD_FAKE_ONCE": "1",
                "UPLOOK_ACCOUNT_PORT": str(port),
                "UPLOOK_NOTIFY_LOG": str(notify_log),
                "UPLOOK_FAKE_NOW_MS": str(overdue_ms),
            })
            # 1) Recorder notices missed wake -> 1 notice ("Dish did not return after sleep").
            r1 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r1.returncode in (0, 1), r1.stderr
            n1 = read_notices(notify_log)
            assert len(n1) == 1 and n1[0]["title"] == "Dish did not return after sleep", n1

            # 2) Dish comes back online -> recorder sends ONE "Dish is back".
            get_json(port, "/__phase/online")
            get_json(port, f"/__set_reported_ms/{back_ms}")
            rec_env["UPLOOK_FAKE_NOW_MS"] = str(back_ms)
            r2 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r2.returncode == 0, r2.stderr
            n2 = read_notices(notify_log)
            assert len(n2) == 2 and n2[1]["title"] == "Dish is back", n2

            # 3) Recorder again + real app answering -> STILL 2 notices total (no duplicate!).
            r3 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r3.returncode == 0, r3.stderr
            app_env = os.environ.copy()
            app_env.update({
                "XDG_DATA_HOME": tmp,
                "UPLOOK_PREVIEW_MODE": "pre5b-answering-asleep",
                "UPLOOK_PREVIEW_STORE_DIR": str(data_dir),
                "UPLOOK_NOTIFY_LOG": str(notify_log),
                "LIBGL_ALWAYS_SOFTWARE": "1",
            })
            r4 = subprocess.run(
                ["xvfb-run", "-a", "-s", "-screen 0 1280x960x24", str(UPLOOK), "--fake-starlink", str(port), "--preview", tmp],
                env=app_env, capture_output=True, text=True, timeout=60,
            )
            assert r4.returncode == 0, r4.stderr
            n3 = read_notices(notify_log)
            assert len(n3) == 2, f"expected exactly 2 notices total, got {n3}"
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0, stats
            print(
                f"pass: dish-back-after-sleep-shared (overdue=1, back=1, after_app_total=2, getPing1009=0)"
            )
        finally:
            srv.terminate()
            srv.wait(timeout=5)


def main():
    test_reopen_rereads()
    test_answering_during_sleep_schedule()
    test_switch_mid_write_names_dish("slow-save", "Saved|switched dishes")
    test_switch_mid_write_names_dish("refused", "refused")
    test_dish_back_after_sleep_shared()
    print("ALL PRE-5B FIX TESTS PASSED")


if __name__ == "__main__":
    main()
