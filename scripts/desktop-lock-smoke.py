#!/usr/bin/env python3
"""Exercise the debug build on two nested outputs using a disposable PAM fixture."""

import argparse
import getpass
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
import tomllib


HARNESS = Path(__file__).with_name("desktop-harness.py")
spec = importlib.util.spec_from_file_location("desktop_harness", HARNESS)
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


def fixture(root, args):
    # The harness process tree uses a disposable PAM stack.
    pam = root / "pam"
    pam.mkdir()
    for name in ("login", "knave-lock"):
        db = root / f"{name}.users"
        db.write_text(f"{getpass.getuser()}:fixture123:{name}\n")
        (pam / name).write_text(
            f"auth required {args.matrix} passdb={db}\n"
            f"account required {args.matrix} passdb={db}\n"
        )
    (pam / "other").write_text("auth required pam_deny.so\n")
    for name in ("nmcli", "wpctl", "pactl", "bluetoothctl"):
        (root / name).symlink_to(shutil.which("false"))
    return dict(
        os.environ,
        PATH=f"{root}:{os.environ['PATH']}",
        PAM_WRAPPER="1",
        PAM_WRAPPER_SERVICE_DIR=str(pam),
        LD_PRELOAD=str(args.wrapper),
        DBUS_SYSTEM_BUS_ADDRESS=f"unix:path={root / 'no-system-bus'}",
    )


def wait_for_harness_slot():
    def is_harness(path):
        try:
            argv = path.read_bytes().split(b"\0")
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            return False
        return b"_serve" in argv and any(
            arg.endswith(b"/desktop-harness.py") or arg == b"desktop-harness.py" for arg in argv
        )

    while sum(is_harness(path) for path in Path("/proc").glob("[0-9]*/cmdline")) >= 2:
        print("Two desktop harness sessions are running. Waiting for a slot.", flush=True)
        time.sleep(5)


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
                if Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")[1:] == [b"lock", b""]:
                    return pid
            except FileNotFoundError:
                continue
        return None

    def wait_until(predicate, message, timeout=15):
        deadline = time.monotonic() + timeout
        while not predicate():
            assert time.monotonic() < deadline, message
            time.sleep(0.1)

    def unlocked():
        return not list((runtime / "knave").glob("locked-*")) and not locker()

    def unlock():
        call("type", "fixture123")
        call("key", "Return")
        wait_until(unlocked, "test password did not restore the desktop")

    time.sleep(1)
    call("record-start", "session-lock")
    shot("desktop")
    call("key", "ctrl+alt+l")
    time.sleep(1)
    shot("lock")
    first = locker()
    assert first
    for crop in ("1280x800+0+0", "960x600+1280+0"):
        value = subprocess.check_output([
            "magick", run / "lock.png", "-crop", crop, "-format", "%[fx:mean]", "info:"
        ])
        assert float(value) > 0.01, f"missing lock UI on output {crop}"

    cli("dispatch", "quit", success=False)
    cli("dispatch", "screenshot", "output", "save", success=False)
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
    wait_until(lambda: locker() not in (None, first), "locker did not restart")
    call("type", "wrong")
    call("key", "Return")
    time.sleep(1)
    shot("rejected")
    assert locker() and list((runtime / "knave").glob("locked-*"))
    time.sleep(3)
    unlock()
    shot("unlocked")
    call("click", 1250, 18, 1)
    time.sleep(1)
    call("click", 1202, 72, 1)
    shot("power")
    call("key", "Return")
    wait_until(locker, "Quick Settings power menu did not lock the session")
    shot("menu-lock")
    unlock()
    shot("restored")
    print(call("record-stop"))
    cli("lock")
    assert locker()
    unlock()
    config_path = run / "config.toml"
    config = tomllib.loads(config_path.read_text())
    config.setdefault("compositor", {})["idle_lock_seconds"] = 4
    config_path.write_text(
        "\n".join(f"{json.dumps(key)} = {harness.toml_value(value)}" for key, value in config.items()) + "\n"
    )
    cli("reload")
    time.sleep(2.5)
    call("key", "Shift_L")
    time.sleep(2.5)
    assert not locker(), "physical input did not reset the idle timer"
    time.sleep(2.3)
    wait_until(locker, "idle lock did not start")
    cli("lock")
    unlock()
    print("Shortcut, IPC, crash containment, authentication, power menu and idle checks passed")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("run", type=Path)
    parser.add_argument("--display", type=int, default=131)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--wrapper", type=Path, default=Path("/usr/lib/libpam_wrapper.so"))
    parser.add_argument("--matrix", type=Path, default=Path("/usr/lib/pam_wrapper/pam_matrix.so"))
    args = parser.parse_args()
    for path in (args.wrapper, args.matrix):
        if not path.is_absolute() or not path.is_file():
            parser.error(f"missing absolute fixture path: {path}")
    with tempfile.TemporaryDirectory() as directory:
        command = [
            "python", HARNESS, "--run", args.run, "start", "--display", str(args.display),
            "--profile", "debug", "--no-vnc", "--two-outputs", "--size", "2240x800",
        ]
        if args.config:
            command.extend(["--config", str(args.config.resolve())])
        wait_for_harness_slot()
        subprocess.run(command, env=fixture(Path(directory), args), check=True)
        try:
            exercise(args.run)
        finally:
            harness.request(args.run, "stop", [])


if __name__ == "__main__":
    main()
