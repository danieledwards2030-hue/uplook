#!/usr/bin/env python3
"""Part 5B maintenance & debug data tests against tools/fake-starlink.py using the
real `uplook` app and real `uplook --record`. Verifies exact requests, at most one
write per click, narrow account-refusal wording, pre-send and post-send expiry,
lost/ambiguous reply handling, dish-switch confirm closing & banner persistence,
router-write.lock contention, saw-silence 10-minute reboot alert suppression, and
strict allowlist debug data redaction across every schema field with getPing1009=0."""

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

ALLOWED_DEVICE_INFO_KEYS = {
    "hardwareVersion", "softwareVersion", "manufacturedVersion", "countryCode",
    "hardwareIndex", "boardRev", "generationNumber", "utcOffsetS",
    "softwarePartitionsEqual", "isDev", "bootcount", "antiRollbackVersion",
    "isHitl", "dishCohoused",
}
ALLOWED_DISH_TOP_KEYS = {
    "deviceInfo", "deviceState", "alerts", "obstructionStats", "readyStates",
    "gpsStats", "softwareUpdateStats", "alignmentStats",
    "secondsToFirstNonemptySlot", "popPingDropRate", "downlinkThroughputBps",
    "uplinkThroughputBps", "popPingLatencyMs", "stowRequested",
    "boresightAzimuthDeg", "boresightElevationDeg", "ethSpeedMbps",
    "isSnrAboveNoiseFloor", "isSnrPersistentlyLow", "swupdateRebootReady",
    "hasSignedCals", "isCellDisabled", "secondsUntilSwupdateRebootPossible",
    "highPowerTestMode", "isMovingFastPersisted", "userDebugModeEnabled",
    "treatAsMetered", "mobilityClass", "classOfService", "softwareUpdateState",
    "rebootReason", "hasActuators", "disablementCode",
    "dlBandwidthRestrictedReason", "ulBandwidthRestrictedReason",
}
ALLOWED_DISH_NESTED = {
    "deviceInfo": ALLOWED_DEVICE_INFO_KEYS,
    "deviceState": {"uptimeS"},
    "alerts": {
        "motorsStuck", "thermalThrottle", "thermalShutdown", "mastNotNearVertical",
        "unexpectedLocation", "slowEthernetSpeeds", "slowEthernetSpeeds100", "roaming",
        "installPending", "isHeating", "powerSupplyThermalThrottle", "isPowerSaveIdle",
        "dbfTelemStale", "lowMotorCurrent", "lowerSignalThanPredicted",
        "obstructionMapReset", "dishWaterDetected", "routerWaterDetected",
        "upsuRouterPortSlow", "noEthernetLink",
    },
    "obstructionStats": {
        "currentlyObstructed", "fractionObstructed", "timeObstructed", "validS",
        "patchesValid", "avgProlongedObstructionDurationS",
        "avgProlongedObstructionIntervalS", "avgProlongedObstructionValid",
    },
    "readyStates": {"cady", "scp", "l1l2", "xphy", "aap", "rf"},
    "gpsStats": {
        "gpsValid", "gpsSats", "noSatsAfterTtff", "inhibitGps",
        "pntFilterConvergenceState",
    },
    "softwareUpdateStats": {
        "softwareUpdateState", "softwareUpdateProgress", "updateRequiresReboot",
    },
    "alignmentStats": {
        "hasActuators", "actuatorState", "attitudeEstimationState", "tiltAngleDeg",
        "boresightAzimuthDeg", "boresightElevationDeg", "desiredBoresightAzimuthDeg",
        "desiredBoresightElevationDeg", "attitudeUncertaintyDeg",
    },
}
ALLOWED_ROUTER_TOP_KEYS = {
    "deviceInfo", "deviceState", "alerts", "captivePortalEnabled",
    "hopsFromController", "pingDropRate", "pingDropRate5m", "pingLatencyMs",
    "dishPingDropRate", "dishPingDropRate5m", "dishPingLatencyMs",
    "popPingDropRate", "popPingDropRate5m", "popPingLatencyMs",
    "popIpv6PingDropRate", "popIpv6PingDropRate5m", "popIpv6PingLatencyMs",
    "isAviation", "isAviationConformed", "secsSinceLastPublicIpv4Change",
    "usingIndividualizedCalibration", "noWanLink", "dishDisablementCode",
}
ALLOWED_ROUTER_NESTED = {
    "deviceInfo": ALLOWED_DEVICE_INFO_KEYS,
    "deviceState": {"uptimeS"},
    "alerts": {
        "thermalThrottle", "installPending", "freshlyFused", "lanEthSlowLink10",
        "lanEthSlowLink100", "highCablePingDropRate", "wanEthPoorConnection",
        "meshTopologyChangingOften", "meshUnreliableBackhaul", "radiusMissingProcess",
        "ethSwitchError", "poeOnDishUnreachable", "poeFuseBlown",
        "poeRouterOvercurrent", "poeOffCurrentNominal", "poeVinOvervoltage",
        "poeVinUndervoltage", "sandboxDisabled", "onlyOverflightBlocked",
        "offlineNetworksDisabled", "wiredMeshNotUsingWanIface",
    },
}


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


def run_maint(
    name: str,
    action: str,
    mode: str,
    expect_banner: str,
    expect_field: str,
    expect_count: int = 1,
    expect_target: str = DISH,
    forbid_banner: str | None = None,
):
    srv, port = start_server("normal")
    try:
        get_json(port, "/__set_motors/yes")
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
            if forbid_banner:
                assert forbid_banner not in banner, f"{name}: forbidden '{forbid_banner}' in '{banner}'"
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0, stats
            assert stats[expect_field] == expect_count, f"{name}: {stats}"
            if expect_count == 1:
                entry = stats["maintHistory"][0]
                assert entry["target"] == expect_target, entry
            print(f"pass: {name} (banner='{banner}', {expect_field}={expect_count}, getPing1009=0)")
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_expired_before_send():
    srv, port = start_server("normal")
    try:
        with tempfile.TemporaryDirectory(prefix="uplook-p5b-exp-pre-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "part5b-expired-before-send",
                "UPLOOK_P5B_PORT": str(port),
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
                if line.startswith("P5B_BANNER="):
                    banner = line.removeprefix("P5B_BANNER=")
            assert banner.startswith("Home:"), f"expected dish name in '{banner}'"
            assert "Nothing was sent" in banner, f"expected 'Nothing was sent' in '{banner}'"
            stats = get_json(port, "/__stats")
            assert stats["rebootCalls"] == 0, f"expected 0 writes when expired before send: {stats}"
            assert stats["getPing1009"] == 0
            print(f"pass: reboot-dish-expired-before (banner='{banner}', rebootCalls=0, getPing1009=0)")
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
            assert stats["rebootCalls"] == 0 and stats["clearMapCalls"] == 0
            assert stats["getPing1009"] == 0
            print("pass: dish-switch closes maintenance confirm (writes=0, getPing1009=0)")
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_maint_switch_keeps_banner():
    srv, port = start_server("write-two-dishes")
    try:
        with tempfile.TemporaryDirectory(prefix="uplook-p5b-swb-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "part5b-maint-switch-banner",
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
                if line.startswith("P5B_SWITCH_MAINT_BANNER="):
                    banner = line.removeprefix("P5B_SWITCH_MAINT_BANNER=")
            assert banner.startswith("Home:"), f"expected 'Home: ...' kept on Travel page, got '{banner}'"
            assert "Reboot sent" in banner, f"expected 'Reboot sent' in '{banner}'"
            stats = get_json(port, "/__stats")
            assert stats["rebootCalls"] == 1 and stats["getPing1009"] == 0
            print(f"pass: maint-switch-keeps-banner (banner='{banner}', rebootCalls=1, getPing1009=0)")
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
            for forbidden in (DISH, ROUTER, "fake-local", "AA:BB:CC", "Starlink.Com.Sso"):
                assert forbidden not in raw, f"LEAKED '{forbidden}' in debug JSON: {raw}"
            parsed = json.loads(raw)
            assert parsed["app"] == "Uplook"
            assert "dishStatus" in parsed and "dishConfig" in parsed
            assert "activeDishAlerts" in parsed
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            assert stats["rebootCalls"] == 0 and stats["clearMapCalls"] == 0
            print("pass: debug-data-redaction (no IDs/MACs/login leaked, writes=0, getPing1009=0)")
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def assert_only_allowed_keys(obj: dict, allowed_top: set, allowed_nested: dict, label: str):
    extra = set(obj.keys()) - allowed_top
    assert not extra, f"{label} leaked non-allowlisted top-level keys: {sorted(extra)}"
    for k, v in obj.items():
        if isinstance(v, dict):
            assert k in allowed_nested, f"{label}.{k} is unexpected nested object"
            sub_extra = set(v.keys()) - allowed_nested[k]
            assert not sub_extra, f"{label}.{k} leaked non-allowlisted keys: {sorted(sub_extra)}"


def test_debug_schema_poison():
    """Fill every string and bytes field in DishGetStatusResponse & WifiGetStatusResponse
    with markers and verify ONLY allowlisted keys appear and NO secret values leak."""
    srv, port = start_server("normal")
    try:
        get_json(port, "/__debug_poison/1")
        with tempfile.TemporaryDirectory(prefix="uplook-p5b-poison-") as tmp:
            env = os.environ.copy()
            env.update({
                "UPLOOK_PREVIEW_MODE": "part5b-debug-poison",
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
            parsed = json.loads(raw)
            assert "dishStatus" in parsed, f"missing dishStatus: {parsed}"
            assert "routerStatus" in parsed, f"missing routerStatus: {parsed}"
            assert_only_allowed_keys(parsed["dishStatus"], ALLOWED_DISH_TOP_KEYS, ALLOWED_DISH_NESTED, "dishStatus")
            assert_only_allowed_keys(parsed["routerStatus"], ALLOWED_ROUTER_TOP_KEYS, ALLOWED_ROUTER_NESTED, "routerStatus")
            for forbidden in (
                DISH,
                ROUTER,
                "2605:59c8",
                "100.64.0.1",
                "203.0.113.5",
                "secret.example.com",
                "ut-marker-999",
                "AA:BB:CC:DD:EE:FF",
                "MARKER_SECRET_XYZ_BYTES",
                "clientKey",
                "dhcpServers",
                "httpServer",
                "ipv6WanAddresses",
                "ipv4WanAddress",
                "connectedRouters",
                "downstreamRouters",
                "buildId",
                "dishId",
            ):
                assert forbidden not in raw, f"LEAKED '{forbidden}' in poisoned debug JSON: {raw}"
            assert "config" not in parsed["routerStatus"], f"wifi.config leaked: {parsed['routerStatus']}"
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            assert stats["rebootCalls"] == 0 and stats["clearMapCalls"] == 0
            print("pass: debug-schema-poison (strict allowlist verified on dishStatus & routerStatus, wifi.config omitted, getPing1009=0)")
    finally:
        srv.terminate()
        srv.wait(timeout=5)


def test_reboot_grace_suppression():
    """Verify saw_silence reboot grace:
    A) Dish answers for 30s at same uptime -> NOT cleared; goes silent 2 min -> 0 alerts;
       returns at 3 min -> cleared, 0 alerts.
    B) Dish stays silent past 10 min -> 0 alerts at 3 min, 1 alert at 11 min."""
    # Case A: answer 30s -> silent 2 min -> return
    with tempfile.TemporaryDirectory(prefix="uplook-p5b-rb-a-") as tmp:
        data_dir = Path(tmp) / "uplook"
        data_dir.mkdir(parents=True, exist_ok=True)
        notify_log = Path(tmp) / "notices.jsonl"
        now_ms = int(datetime.now(timezone.utc).timestamp() * 1000)
        (data_dir / "pending-reboots.json").write_text(json.dumps({
            "dishes": {DISH: {"startedMs": now_ms, "baselineUptimeS": 54321, "sawSilence": False}}
        }))
        srv, port = start_server("dish-off-quiet-return")
        try:
            rec_env = os.environ.copy()
            rec_env.update({
                "XDG_DATA_HOME": tmp,
                "UPLOOK_RECORD_FAKE_ONCE": "1",
                "UPLOOK_ACCOUNT_PORT": str(port),
                "UPLOOK_NOTIFY_LOG": str(notify_log),
            })
            # 1) Dish still answers at t=30s (same uptime 54321) -> must NOT clear!
            get_json(port, "/__phase/online")
            rec_env["UPLOOK_FAKE_NOW_MS"] = str(now_ms + 30_000)
            r1 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r1.returncode == 0, r1.stderr
            pending = json.loads((data_dir / "pending-reboots.json").read_text())
            assert DISH in pending.get("dishes", {}), f"cleared prematurely while dish still answered at 30s: {pending}"
            assert not pending["dishes"][DISH].get("sawSilence", False)

            # 2) Dish goes silent for 2 min (t=1m, t=2m) -> sawSilence=True, 0 alerts!
            get_json(port, "/__phase/offline")
            rec_env["UPLOOK_FAKE_NOW_MS"] = str(now_ms + 60_000)
            r2 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r2.returncode in (0, 1), r2.stderr
            rec_env["UPLOOK_FAKE_NOW_MS"] = str(now_ms + 2 * 60_000)
            r3 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r3.returncode in (0, 1), r3.stderr
            pending2 = json.loads((data_dir / "pending-reboots.json").read_text())
            assert DISH in pending2.get("dishes", {}), f"cleared while silent: {pending2}"
            assert pending2["dishes"][DISH].get("sawSilence") is True, f"expected sawSilence=true: {pending2}"
            assert len(read_notices(notify_log)) == 0, f"unexpected alert during 2m silent reboot: {read_notices(notify_log)}"

            # 3) Dish returns at t=3m -> cleared, 0 alerts!
            get_json(port, "/__phase/online")
            rec_env["UPLOOK_FAKE_NOW_MS"] = str(now_ms + 3 * 60_000)
            r4 = subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert r4.returncode == 0, r4.stderr
            pending3 = json.loads((data_dir / "pending-reboots.json").read_text())
            assert DISH not in pending3.get("dishes", {}), f"expected cleared after return: {pending3}"
            assert len(read_notices(notify_log)) == 0, f"unexpected alert after return: {read_notices(notify_log)}"
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            print("pass: reboot-grace-30s-silence-return (kept at 30s, sawSilence at 2m, cleared on return, alerts=0, getPing1009=0)")
        finally:
            srv.terminate()
            srv.wait(timeout=5)

    # Case B: stays silent past 10 minutes -> 1 alert after 10 minutes
    with tempfile.TemporaryDirectory(prefix="uplook-p5b-rb-b-") as tmp:
        data_dir = Path(tmp) / "uplook"
        data_dir.mkdir(parents=True, exist_ok=True)
        notify_log = Path(tmp) / "notices.jsonl"
        now_ms = int(datetime.now(timezone.utc).timestamp() * 1000)
        (data_dir / "pending-reboots.json").write_text(json.dumps({
            "dishes": {DISH: {"startedMs": now_ms, "baselineUptimeS": 54321, "sawSilence": False}}
        }))
        srv, port = start_server("dish-off-quiet-return")
        try:
            get_json(port, "/__phase/offline")
            rec_env = os.environ.copy()
            rec_env.update({
                "XDG_DATA_HOME": tmp,
                "UPLOOK_RECORD_FAKE_ONCE": "1",
                "UPLOOK_ACCOUNT_PORT": str(port),
                "UPLOOK_NOTIFY_LOG": str(notify_log),
                "UPLOOK_FAKE_NOW_MS": str(now_ms + 3 * 60_000),
            })
            subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            assert len(read_notices(notify_log)) == 0, "must suppress inside 10 min"
            rec_env["UPLOOK_FAKE_NOW_MS"] = str(now_ms + 11 * 60_000)
            subprocess.run([str(UPLOOK), "--record"], env=rec_env, capture_output=True, text=True, timeout=30)
            notices = read_notices(notify_log)
            assert len(notices) == 1, f"expected exactly 1 offline alert after 10m, got {notices}"
            stats = get_json(port, "/__stats")
            assert stats["getPing1009"] == 0
            print("pass: reboot-grace-stays-silent-10m (0 alerts at 3m, 1 alert at 11m, getPing1009=0)")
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
                stats_mid = get_json(port, "/__stats")
                assert stats_mid["rebootCalls"] == 0, f"reboot bypassed router-write.lock! {stats_mid}"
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
    run_maint("reboot-dish-grpc12", "reboot_dish", "grpc-12", "Starlink doesn't allow this through your account.", "rebootCalls")
    run_maint("reboot-dish-http429", "reboot_dish", "http-429", "Couldn't do this right now.", "rebootCalls", forbid_banner="Starlink doesn't allow")
    run_maint("reboot-dish-http500", "reboot_dish", "http-500", "Couldn't do this right now.", "rebootCalls", forbid_banner="Starlink doesn't allow")
    run_maint("reboot-dish-lost", "reboot_dish", "lost", "couldn't confirm this", "rebootCalls")
    run_maint("reboot-dish-status14", "reboot_dish", "status14", "couldn't confirm this", "rebootCalls")
    run_maint("reboot-dish-http504", "reboot_dish", "http-504", "couldn't confirm this", "rebootCalls")
    run_maint("reboot-dish-expired-after", "reboot_dish", "expired-after-send", "may have been sent", "rebootCalls")
    test_expired_before_send()
    run_maint("clear-map-ok", "clear_map", "normal", "Obstruction map reset", "clearMapCalls")
    run_maint("clear-map-refused", "clear_map", "refused", "Starlink doesn't allow this through your account.", "clearMapCalls")
    run_maint("reboot-router-ok", "reboot_router", "normal", "Router reboot sent", "rebootCalls", expect_target=ROUTER)
    run_maint("reboot-router-refused", "reboot_router", "refused", "Starlink doesn't allow this through your account.", "rebootCalls", expect_target=ROUTER)
    test_dish_switch_closes_maint_confirm()
    test_maint_switch_keeps_banner()
    test_debug_data_redaction()
    test_debug_schema_poison()
    test_reboot_grace_suppression()
    test_router_reboot_respects_lock()
    print("ALL PART 5B MAINTENANCE TESTS PASSED")


if __name__ == "__main__":
    main()
