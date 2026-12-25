#!/usr/bin/env python3
"""Tests the cross-process router write lock with the real Uplook binary and fake Starlink.

Covers item 16:
1. release: app waits and reports 'Waiting for a rule to finish' while another process holds
   router-write.lock, then completes and confirms once the lock is released.
2. crash: killing (SIGKILL) a process holding router-write.lock frees the OS lock immediately
   so the app proceeds and confirms without getting stuck.
3. timeout: holding router-write.lock past 30 seconds makes the app give up with a clear
   timeout message and send zero router writes.
"""

import fcntl
import json
import os
import signal
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UPLOOK_BIN = ROOT / "target" / "debug" / "uplook"


def get_stats(port: int):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/__stats", timeout=5) as r:
        return json.loads(r.read().decode())


def spawn_lock_holder(lock_path: Path):
    """Spawn a child process that acquires an exclusive flock on lock_path and prints LOCKED."""
    code = (
        "import fcntl, sys, time\n"
        f"f = open({str(lock_path)!r}, 'a+')\n"
        "fcntl.flock(f.fileno(), fcntl.LOCK_EX)\n"
        "print('LOCKED', flush=True)\n"
        "try:\n"
        "    sys.stdin.read()\n"
        "except KeyboardInterrupt:\n"
        "    pass\n"
    )
    proc = subprocess.Popen(
        [sys.executable, "-u", "-c", code],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    line = proc.stdout.readline().strip()
    assert line == "LOCKED", f"lock holder failed to lock: {line!r} {proc.stderr.read()}"
    return proc


def run_case(mode: str):
    assert UPLOOK_BIN.exists(), f"build uplook first: {UPLOOK_BIN} missing"
    with tempfile.TemporaryDirectory(prefix=f"uplook-lock-{mode}-") as tmp:
        tmp_path = Path(tmp)
        store_dir = tmp_path / "store"
        out_dir = tmp_path / "out"
        store_dir.mkdir(mode=0o700)
        out_dir.mkdir(mode=0o700)
        lock_file = store_dir / "router-write.lock"

        holder = spawn_lock_holder(lock_file)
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
                    "UPLOOK_PREVIEW_MODE": "part4-lock",
                    "UPLOOK_PREVIEW_LOCK_EXPECT": mode,
                    "UPLOOK_PREVIEW_STORE_DIR": str(store_dir),
                    "UPLOOK_HOST_IP": "192.168.1.10",
                }
            )
            app = subprocess.Popen(
                [
                    "xvfb-run",
                    "-a",
                    str(UPLOOK_BIN),
                    "--fake-starlink",
                    str(port),
                    "--preview",
                    str(out_dir),
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                env=env,
            )

            saw_waiting = False
            output_lines = []
            try:
                for out_line in app.stdout:
                    output_lines.append(out_line.rstrip())
                    if "P4_LOCK_WAITING=true" in out_line and not saw_waiting:
                        saw_waiting = True
                        if mode == "release":
                            # Close stdin so holder exits cleanly and unlocks.
                            holder.stdin.close()
                            holder.wait(timeout=5)
                        elif mode == "crash":
                            # Simulate a hard crash holding the lock.
                            os.kill(holder.pid, signal.SIGKILL)
                            holder.wait(timeout=5)
                rc = app.wait(timeout=60)
            finally:
                if app.poll() is None:
                    app.kill()
                    app.wait(timeout=5)

            stats = get_stats(port)
            joined = "\n".join(output_lines)
            assert saw_waiting, f"{mode}: app never entered waiting state:\n{joined}"
            assert rc == 0, f"{mode}: uplook exited {rc}:\n{joined}"
            assert stats["getPing1009"] == 0, f"{mode}: get_ping 1009 sent!"
            if mode == "timeout":
                assert stats["routerSetConfig"] == 0, (
                    f"{mode}: expected 0 router writes on timeout, got {stats['routerSetConfig']}"
                )
            else:
                assert stats["routerSetConfig"] == 1, (
                    f"{mode}: expected 1 router write, got {stats['routerSetConfig']}"
                )
            print(f"pass: lock-{mode} (waiting={saw_waiting}, writes={stats['routerSetConfig']}, getPing1009=0)")
        finally:
            if holder.poll() is None:
                holder.kill()
                holder.wait(timeout=5)
            srv.terminate()
            srv.wait(timeout=5)


def main():
    for mode in ("release", "crash", "timeout"):
        run_case(mode)
    print("ALL ROUTER LOCK TESTS PASSED")


if __name__ == "__main__":
    main()
