# Desktop test harness

For testing binaries from a feature worktree, invoke `scripts/desktop-harness.py`
from that worktree. It selects `knave` from that worktree's `target/` and runs the workspace binaries in a private Xvfb/Winit desktop with software
rendering, isolated runtime/configuration and D-Bus. It never changes your normal
desktop configuration. Direct TTY/DRM, physical devices, hardware acceleration,
and portal activation need separate testing.
Mesa software rendering uses four worker threads; the video encoder uses two.

## Dependencies and builds

On Arch Linux:

```sh
sudo pacman -S --needed python xorg-server-xvfb xorg-xauth xdotool imagemagick ffmpeg x11vnc
```

Build the feature's affected components before starting; the harness does not
build or select installed copies from PATH:

```sh
cargo build --workspace --release --locked
```

Use `start --profile debug` to select the worktree's debug artifacts.
Python 3.11 or newer is required.

## Agent workflow

From the Knave repository, choose a new directory for each feature demonstration:

```sh
h=(python3 scripts/desktop-harness.py --run build/desktop-harness/my-feature)
"${h[@]}" start
"${h[@]}" record-start feature-demo
"${h[@]}" key Super_L
"${h[@]}" click 460 54
"${h[@]}" type kitty
"${h[@]}" key Return
"${h[@]}" snapshot
"${h[@]}" screenshot feature-result
"${h[@]}" record-stop
```

Coordinates refer to the 1280×800 screen; `click X Y --button 3` sends a right
click and buttons 4/5 scroll. `key` takes xdotool key names/combinations, such as
`Escape`, `ctrl+a`, and `Super_L+2`. Inspect screenshots and wait for the expected
desktop state between actions. After typing in a terminal, `key Return` executes
the command. A video records behavior; supplement it with assertions that prove
the intended result. State and input commands fail if a required process exits.

`start --config /path/to/config.toml` tests a private normalized copy of that
configuration. All source values are retained except the session backend,
restart policy and portal enablement, which are forced for isolated
testing. Comments/formatting are not retained in the copy. Shell role settings
are respected. The original file is never modified.
Only an explicitly configured environment file is copied into the run directory;
an incidental sibling file named `environment` is not imported.

The matching Knave Shell build must support the private
`KNAVE_HARNESS_READY_DIR` handshake. The harness waits for per-role markers in its
fresh runtime directory, then retries a real control-socket status request until
the daemon is listening. Shell signals require configured Wayland/GPU state and
a desktop snapshot. The bar additionally waits for a compositor frame callback;
the hidden Overview signals when its configured service can handle desktop state.
An older Shell build times out and is cleaned up instead of reporting readiness.

Use `start --display 94 --vnc-port 5994` for another concurrent session. The
default display is :92, VNC port 5992. `--size 1600x900` changes the screen size.
`--no-vnc` supports agent-only tests without x11vnc. Existing run directories,
occupied displays/ports and existing artifact filenames are rejected.

## Test it yourself over SSH

Leave the harness running after the agent stops the recording. On the SSH host:

```sh
"${h[@]}" status
cat build/desktop-harness/my-feature/vnc-password.txt
```

On your own computer, open a tunnel (replace the SSH destination):

```sh
ssh -N -L 15992:127.0.0.1:5992 USER@SSH_HOST
```

Connect a VNC viewer to `127.0.0.1:15992` using the generated password. This is
the same desktop the agent controls; clicks and typing are live, and recordings
can include your testing. Coordinate control with the agent to avoid simultaneous
input. VNC listens only on IPv4 loopback and requires a random per-run password.
The X server uses a private Xauthority cookie and does not listen on TCP.
VNC password-file creation passes the secret through stdin, never process arguments.
The eight-character URL-safe password carries 48 bits of random entropy within
the legacy VNC authentication length limit.

When finished:

```sh
"${h[@]}" stop
```

Stop finalizes an active video and shuts down owned process groups, including
launched applications, then removes temporary sockets. Artifacts are retained.
Unexpected child exits also trigger cleanup. An abrupt host shutdown or SIGKILL
cannot guarantee MP4 finalization or cleanup; inspect the run logs in that case.

## Evidence and smoke test

Each run saves `manifest.json` (binary paths/hashes, repository commits and dirty
status), `config.toml`, component logs, `actions.jsonl`, screenshots and MP4s.
Recordings include the cursor, use H.264 at 20 fps, have no audio and are finalized
with metadata at the matching `.json` path. The run directory is private to your
user. Typed text is stored in the action log; avoid entering credentials in demos.

Run the actual desktop smoke test, including a recorded demonstration:

```sh
python3 scripts/desktop-harness-smoke.py --run build/desktop-harness/smoke-001
```

It opens Overview, searches/launches Kitty, verifies a command typed inside Kitty
by reading its output file, clicks between workspaces, validates the MP4 with
ffprobe, writes `smoke-result.json`, and stops its session. Kitty and its desktop
entry must be installed. It defaults to display :93 and VNC port 5993; both can be
overridden. For an interactive feature handoff, use the manual workflow and leave
the session running. Share the video path, the relevant assertions, and VNC tunnel
instructions with the user.

## Synthetic workspace gestures

Start with `--gesture-test` to opt into a private Winit-only gesture injector.
The harness removes inherited test flags; ordinary starts never enable it.
`gesture '{"op":"begin","fingers":3}'`,
`gesture '{"op":"update","x":-80,"y":0}'`, and
`gesture '{"op":"end","cancelled":false}'` call the same handlers as libinput.
`query` reports active workspace and current visual displacement; `remove`
simulates device removal. An optional `device` identifies an input stream.
This is test transport, not a desktop IPC/knavectl action.

## Native file drag-and-drop

With a debug workspace build, run:

```sh
python3 scripts/desktop-dnd-smoke.py --run /tmp/knave-dnd-001
```

Requires PyGObject with GTK 3 and GdkPixbuf. Two separate native Wayland clients
exercise a file-URI drop, drag-icon pixels and hotspot placement, pointer movement,
and icon cleanup on accepted/rejected drops and source disconnect. The runner
records MP4s, screenshots, assertions and compositor resource samples around ten
rejected drags, then stops its applications and harness. It does not establish
XWayland interoperability or direct-TTY/GPU behavior.

## Overview window controls

After a debug workspace build, run the GTK4/libadwaita and GTK3 checks:

```sh
python3 scripts/desktop-overview-controls-smoke.py --run /tmp/overview-foliate --app foliate
python3 scripts/desktop-overview-controls-smoke.py --run /tmp/overview-evince --app evince
```

Evince requires `/usr/share/doc/speex/manual.pdf`. The runner verifies the
four hover controls, repeated float/tile actions, and compositor resource
counts. Inspect the client-header and hover screenshots, and use the saved MP4
and assertions to review the interaction. Wayland protocol tests separately
cover CSD/SSD negotiation and the XWayland tests cover Motif hints.

## Native Wayland pointer-lock probe

Run the headless Villain probe with a private runtime and configuration directory:

```sh
(
    run=$(mktemp -d)
    trap 'rm -rf "$run"' EXIT
    XDG_RUNTIME_DIR="$run" XDG_CONFIG_HOME="$run/config" \
        cargo test --locked -p villain native_wayland_pointer_lock_probe -- --ignored --nocapture
)
```

The probe maps one native Wayland window and uses virtual input to check
ordinary pointer delivery before requesting a lock. It then checks that the
lock activates, motion deltas reach the client with a stationary cursor and no
absolute motion events, and unlocking applies the cursor-position hint without
a nonzero relative delta. Builds without the two required globals fail with
both missing interface names. The probe exercises Villain's Wayland client and
virtual input paths. Physical devices, XWayland, and Proton require separate
verification.

## Multiple nested outputs

Build the workspace and run the output smoke test. It requires Kitty and
`wayland-info` in addition to the standard harness dependencies.

```sh
cargo build --workspace --locked
python3 scripts/desktop-multi-output-smoke.py --run /tmp/knave-two-outputs-001
```

The script verifies two Wayland outputs with a bar and wallpaper on each,
opens distinct windows, and checks that switching either output preserves
the other output's workspace pixels. It also opens Overview on both outputs
and launches an application from Overview on the right. It records an MP4
and saves screenshots, Wayland output information and JSON assertions.

The tray output check right-clicks a real StatusNotifierItem on both bars and
verifies its menu stays within the originating output, dismisses on Escape or
an outside click, reopens, and dispatches an exported action.

```sh
python3 scripts/desktop-tray-output-smoke.py --run /tmp/knave-tray-output-001
```

To interact with the same layout through VNC, use the ordinary harness workflow
with `start --two-outputs --size 2240x800`. The 1280×800 left output and 960×600
right output each begin on their local workspace 1. Click an output or use
the monitor focus shortcuts to focus it. Numbered shortcuts, relative shortcuts,
and workspace history operate on the focused output. Each bar and Overview
show the workspaces for their own output. Press Super by itself to open Overview
on the focused output.

Use `start --three-outputs --size 2400x800` for a three-output session.
The monitor shortcuts are `MOD+Backslash` to focus the next output and
`MOD+Shift+Backslash` to move the focused window there and follow it.

Extended workspace policy is set at session startup through
`compositor.workspace.mode`:

- `independent` is the default. Each output has its own workspace list and local
  numbers. Display rules can override its starting count and whether it grows.
- `synchronized` changes every output to the same workspace number together. Each
  output still has its own windows and tiling area.
- `globally_unique` assigns globally numbered workspaces to outputs. A numbered
  binding focuses the output that owns the requested workspace. Relative
  navigation stays on the current output. Each monitor can have a fixed count
  or grow dynamically. Set its policy on a display rule.

```toml
[compositor.workspace]
mode = "globally_unique"
predefined = 2

[[compositor.output.display]]
name = "DP-1"
workspaces = { count = 1, dynamic = false }

[[compositor.output.display]]
name = "DP-2"
workspaces = { count = 3, dynamic = false, ids = [2, 4, 6] }
```

Unmatched outputs start with the predefined count and grow dynamically. To use
the same per-output counts with local numbering, set `mode = "independent"`
and omit `ids`. Globally Unique mode accepts optional `ids` to reserve initial
global IDs. Remaining IDs
are assigned in output order, one workspace per output per round. Dynamic
workspaces append after the largest initial ID. The desktop
snapshot and explicit CLI workspace targets use global IDs in all modes.
Single-output and mirror modes use one workspace list.

Run the workspace mode smoke check with Kitty and ImageMagick installed. It
records a clip for each policy and verifies monitor shortcuts, workspace
ownership, and the output on which Overview renders.

```sh
python3 scripts/desktop-workspace-modes-smoke.py --run /tmp/knave-modes-001
```

## Polkit dialog

Build the debug workspace and the Shell unit-test executable.

```sh
cargo build --workspace --locked
cargo test --locked -p knave-shell --lib --no-run
python3 scripts/desktop-harness.py --run /tmp/knave-polkit start --profile debug --no-vnc
python3 scripts/desktop-polkit-smoke.py /tmp/knave-polkit target/debug/deps/knave_shell-HASH
python3 scripts/desktop-harness.py --run /tmp/knave-polkit stop
```

Use the executable path printed by Cargo. The test-only conversation exercises
a rejected password followed by a retry, selection and editing, successful
delivery and cancellation. Screenshots and
`polkit-auth.mp4` are saved in the run directory. The fixture uses synthetic
responses and opens only the nested Wayland socket. Host Polkit, PAM and the
fingerprint reader require separate verification.

## Session lock

Build the debug workspace. Install the normal harness dependencies, ImageMagick,
and pam_wrapper (including pam_matrix). Run with a fresh directory.

```sh
python scripts/desktop-lock-smoke.py /tmp/knave-lock-test --display 131
```

Use `--wrapper` and `--matrix` for nonstandard absolute paths, and `--config`
to exercise a different appearance. The nested harness uses a disposable PAM
fixture. The script exercises
two outputs, rejected and accepted test credentials, locker crash and recovery,
blocked quit, shortcut, CLI, power menu and idle reload. Inspect the screenshots
and session-lock.mp4. Never enter real credentials into a recorded desktop.

## Notifications

After building the debug workspace, use a fresh directory and an unused display.
The smoke test needs Python GObject bindings, Kitty and notify-send in addition
to the harness dependencies.

```sh
python3 scripts/desktop-notification-smoke.py --run /tmp/knave-notifications --display 96
```

It exercises banner delivery, keyboard actions, history, focus restoration and
service restart on private buses. Use `--light` or `--high-contrast` for another
appearance and `--size` to check smaller outputs.

## Quick Settings

After a debug workspace build, run the Quick Settings smoke test with a fresh
directory and an unused X display.

```sh
python3 scripts/desktop-quick-settings-smoke.py --run /tmp/knave-quick-settings --display 143
```

The runner starts the nested harness with a private system bus for NetworkManager,
BlueZ, and the power-profiles service. It exports an MPRIS player on the nested
session bus and isolates the audio and brightness commands. The test checks
network activation, radio restoration, Bluetooth pairing and battery reporting,
media controls, Night Light, and application handoffs. It saves screenshots,
a recording, resource samples, and an assertion report. Physical radios,
hardware brightness, and installed desktop sessions need separate checks.

## Update notification

Build the workspace and run the update smoke test with a fresh directory:

```sh
python3 scripts/desktop-update-smoke.py --run /tmp/knave-update-001
```

It runs the desktop with a fake per-user install record, a `file://` release site
and a stub installer, through the `KNAVE_UPDATE_RECORD`, `KNAVE_UPDATE_SITE_URL`,
`KNAVE_UPDATE_INITIAL_DELAY` and `KNAVE_UPDATE_INTERVAL` overrides. It waits for
the "Knave 0.0.2 is available" banner, clicks Update, and verifies that the stub
received `--user --yes --stable`, that "Updating Knave…" is replaced by the
installed notification, that the version is announced only once, and that
editing `[updates] check` is applied by the automatic reload. It records an MP4
and screenshots and writes `update-smoke-result.json`. `pkexec` (system
installs) cannot run in the private desktop; the system command line is covered
by unit tests only.
