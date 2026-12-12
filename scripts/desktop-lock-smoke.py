#!/usr/bin/env python3
"""Exercise the debug build on two nested outputs using a disposable PAM fixture."""

import argparse
import getpass
import importlib.util
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import tempfile
import time


HARNESS = Path(__file__).with_name("desktop-harness.py")
spec = importlib.util.spec_from_file_location("desktop_harness", HARNESS)
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


def fixture(root, args):
    # Only this child uses the test PAM stack. Never modify system PAM files.
    pam = root / "pam"
    pam.mkdir()
    db = root / "users"
    db.write_text(f"{getpass.getuser()}:fixture123:swaylock\n")
    (pam / "other").write_text("auth required pam_deny.so\n")
    (pam / "swaylock").write_text(f"auth required {args.matrix} passdb={db}\n")
    wrapper = root / "swaylock"
    wrapper.write_text(
        "#!/bin/sh\n"
        f"export PAM_WRAPPER=1 PAM_WRAPPER_SERVICE_DIR={shlex.quote(str(pam))}\n"
        f"export LD_PRELOAD={shlex.quote(str(args.wrapper))}\n"
        f'exec {shlex.quote(str(args.locker))} "$@"\n'
    )
    wrapper.chmod(0o700)
    for name in ("nmcli", "wpctl", "pactl", "bluetoothctl"):
        (root / name).symlink_to(shutil.which("false"))
    return dict(os.environ, PATH=f"{root}:{os.environ['PATH']}")


def descendants(pid):
    try:
        children = Path(f"/proc/{pid}/task/{pid}/children").read_text().split()
    except FileNotFoundError:
        return
    for child in map(int, children):
        yield child
        yield from descendants(child)


def exercise(run):
    def call(op, *values):
        return harness.request(run, op, list(values))

    def shot(name):
        time.sleep(0.65)
        call("screenshot", name)

    parent = call("status")["processes"]["session"]
    runtime = Path(json.loads((run / "manifest.json").read_text())["runtime"])
    control = next((runtime / "knave").glob("desktop-wayland-*.sock"))

    def cli(*args, success=True):
        result = subprocess.run(
            ["target/debug/knave", *args], timeout=6, capture_output=True,
            env=dict(os.environ, KNAVE_SOCKET=str(control)),
        )
        assert (result.returncode == 0) == success, result

    def locker():
        for pid in descendants(parent):
            try:
                if Path(f"/proc/{pid}/comm").read_text().strip() == "swaylock":
                    return pid
            except FileNotFoundError:
                continue
        return None

    def unlock():
        call("type", "fixture123")
        call("key", "Return")
        time.sleep(1)
        assert not locker(), "test password did not restore the desktop"

    time.sleep(1)
    call("record-start", "session-lock")
    shot("desktop")
    call("key", "ctrl+alt+l")
    time.sleep(1)
    shot("lock")
    first = locker()
    assert first
    cli("dispatch", "quit", success=False)
    call("key", "Super_L+2")
    shot("blocked")
    os.kill(first, signal.SIGKILL)
    time.sleep(1)
    shot("crash")
    assert subprocess.check_output([
        "magick", run / "crash.png", "-format", "%[fx:maxima]", "info:"
    ]).strip() == b"0", "locker death exposed non-black pixels"
    call("key", "space")
    time.sleep(1)
    shot("recovered")
    assert locker() and locker() != first
    call("type", "wrong")
    call("key", "Return")
    time.sleep(1)
    shot("rejected")
    assert locker()
    time.sleep(3)
    unlock()
    shot("unlocked")
    call("click", 1250, 18, 1)
    time.sleep(1)
    call("click", 1202, 72, 1)
    shot("power")
    call("click", 1190, 102, 1)
    time.sleep(1)
    shot("menu-lock")
    assert locker()
    unlock()
    shot("restored")
    print(call("record-stop"))
    cli("dispatch", "lock")
    assert locker()
    unlock()
    with (run / "config.toml").open("a") as config:
        config.write("\n[compositor]\nidle_lock_seconds = 4\n")
    cli("reload")
    time.sleep(2.5)
    call("key", "Shift_L")
    time.sleep(2.5)
    assert not locker(), "physical input did not reset the idle timer"
    time.sleep(2.3)
    assert locker(), "idle lock did not start"
    unlock()
    print("Shortcut, IPC, crash containment, authentication, power menu and idle checks passed")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("run", type=Path)
    parser.add_argument("--display", type=int, default=131)
    parser.add_argument("--locker", type=Path, default=Path("/usr/bin/swaylock"))
    parser.add_argument("--wrapper", type=Path, default=Path("/usr/lib/libpam_wrapper.so"))
    parser.add_argument("--matrix", type=Path, default=Path("/usr/lib/pam_wrapper/pam_matrix.so"))
    args = parser.parse_args()
    for path in (args.locker, args.wrapper, args.matrix):
        if not path.is_absolute() or not path.is_file():
            parser.error(f"missing absolute fixture path: {path}")
    with tempfile.TemporaryDirectory() as directory:
        subprocess.run([
            "python", HARNESS, "--run", args.run, "start", "--display", str(args.display),
            "--profile", "debug", "--no-vnc", "--two-outputs", "--size", "2240x800",
        ], env=fixture(Path(directory), args), check=True)
        try:
            exercise(args.run)
        finally:
            harness.request(args.run, "stop", [])


if __name__ == "__main__":
    main()
