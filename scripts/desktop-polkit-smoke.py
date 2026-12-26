#!/usr/bin/env python3
"""Drive the test-only Polkit conversation on an existing nested desktop."""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import time


spec = importlib.util.spec_from_file_location(
    "desktop_harness", Path(__file__).with_name("desktop-harness.py")
)
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)


def exercise(run, fixture):
    def call(command, *args):
        return harness.request(run, command, list(args))

    call("status")
    runtime = Path(json.loads((run / "manifest.json").read_text())["runtime"])
    socket = next((runtime / "knave").glob("desktop-wayland-*.sock"))
    env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime),
               WAYLAND_DISPLAY=socket.name.removeprefix("desktop-").removesuffix(".sock"),
               LIBGL_ALWAYS_SOFTWARE="1", LP_NUM_THREADS="4", WGPU_BACKEND="gl")

    def preview(name, drive):
        log = run / f"polkit-{name}.log"
        with log.open("x") as output, subprocess.Popen(
            [str(fixture), "--ignored", "--exact", "polkit::tests::live_dialog", "--nocapture"],
            env=env, stdout=output, stderr=subprocess.STDOUT,
        ) as process:
            def wait_for(marker):
                deadline = time.monotonic() + 15
                while marker not in log.read_text():
                    if process.poll() is not None or time.monotonic() >= deadline:
                        raise RuntimeError(f"missing {marker!r}; inspect {log}")
                    time.sleep(0.05)

            try:
                wait_for("POLKIT_PREVIEW: first frame")
                time.sleep(0.5)
                drive(wait_for)
                if process.wait(timeout=10) != 0:
                    raise RuntimeError(f"dialog fixture failed; inspect {log}")
            finally:
                if process.poll() is None:
                    process.kill()

    def conversation(wait_for):
        call("screenshot", "polkit-password")
        call("type", "wrong")
        call("key", "Return")
        wait_for("POLKIT_PREVIEW: prompt 1")
        time.sleep(1)
        call("screenshot", "polkit-retry")
        call("type", "fixture-user")
        call("key", "Return")
        wait_for("POLKIT_PREVIEW: prompt 2")
        time.sleep(0.6)
        call("type", "knaveXtest")
        call("key", "Home", "Right", "Right", "Right", "Right", "Right", "Delete")
        call("type", "-")
        call("key", "shift+End")
        call("screenshot", "polkit-selection")
        time.sleep(1)
        call("key", "End", "Return")
        wait_for("POLKIT_PREVIEW: accepted edited response")

    def cancel(wait_for):
        call("type", "discard-me")
        time.sleep(0.6)
        call("key", "Escape")
        wait_for("POLKIT_PREVIEW: cancelled")

    call("record-start", "polkit-auth")
    try:
        preview("conversation", conversation)
        preview("cancel", cancel)
        time.sleep(0.5)
    finally:
        call("record-stop")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("fixture", type=Path, help="Debug knave-shell unit-test executable")
    options = parser.parse_args()
    exercise(options.run.resolve(strict=True), options.fixture.resolve(strict=True))
