# Villain

> This document was imported from the standalone `villain` repository. The crate
> now lives at `crates/villain` in the Knave monorepo; the build and harness
> commands below still assume a separate checkout.

Villain is the compositor and window manager for the independent Knave Desktop
Environment. It owns Wayland protocol handling, window layout, focus,
workspaces, input policy, rendering, and direct seat/output access.

Knave owns session startup, persistent configuration, public desktop commands,
and the shell. Villain does not integrate with GNOME, KDE, Qt, or another host
desktop. Winit is a nested development backend; the direct TTY backend is the
independent desktop runtime.

## Runtime backends

    knave --internal compositor --tty
    knave --internal compositor --winit

With no option, backend selection follows the repository's safe environment
policy. The TTY path requires a real local VT/seat and performs DRM/KMS setup.
It drives up to two displays connected at startup on the selected DRM device,
placed left to right in connector order with workspace 1 on the left and
workspace 2 on the right; each CRTC flips independently. Hotplug, more than
two displays, and multiple GPUs are not handled yet.
The Winit path runs nested inside an existing Wayland or X11 desktop for
development and tests. Compilation does not prove either path can acquire a
seat, GPU, or display.

Villain handles SIGINT and SIGTERM through its calloop event loop, allowing
the Wayland socket and lock to be removed on normal shutdown and initialization
failure. The session supervisor still owns process termination and restart
policy. Direct-session environment activation uses one bounded worker and is
cancellable during shutdown; nested Winit mode does not modify the host
activation environment.

## Build and install

Villain is Cargo-first:

    cargo fmt --all -- --check
    cargo test --workspace
    cargo clippy --workspace --all-targets -- -D warnings
    cargo build --release --locked

Install the compositor to the user prefix, system prefix, or an explicit
staging prefix:

    scripts/villain/install.sh --user
    scripts/villain/install.sh --system
    scripts/villain/install.sh --prefix "$PWD/stage"

The installer installs the single `knave` executable, including Villain, Shell,
session, and control process modes.

## Knave desktop IPC

Villain serves Knave's private internal JSON-lines messages at:

    $XDG_RUNTIME_DIR/knave/desktop-$WAYLAND_DISPLAY.sock

The socket is mode 0600 and the containing directory is mode 0700. KNAVE_SOCKET
overrides the derived path for isolated tests. The wire types and client live
in the non-published `knave-desktop-api` crate. This socket is an implementation
detail; external tools use the CLI and standard Wayland/D-Bus interfaces.

Control commands are issued through `knave`:

    knave version
    knave snapshot
    knave windows
    knave workspaces
    knave dispatch workspace 2
    knave dispatch focus-window 1
    knave dispatch minimize
    knave dispatch exec kitty

## Configuration

The canonical configuration is `~/.config/knave/config.toml`, owned by Knave.
Compositor settings live under `[compositor]` with modkey, input,
environment_file, and bind entries. Villain receives the validated projection
during session startup and reload. The unreleased format has no schema version
or root-level compatibility projection.

Virtual-keyboard protocol clients are allowed by default. Set
`allow_virtual_keyboard = false` under `[compositor.input]` to deny all such clients;
Villain applies this policy on startup and config reload.

The tracked `config.example.toml` demonstrates the `[compositor]` section of
Knave's canonical config. Villain does not install a separate config file.

`compositor.switch_to_new_window_workspace` defaults to `true`. When a new
window is placed on another workspace by a placement rule, or uses a launch
workspace because it has no placement rule, Villain switches to that workspace
before focusing the window. Set the option to `false` to keep the current
workspace active when a new window is placed elsewhere.

## Repository boundaries

| Area | Owner |
| --- | --- |
| Session lifecycle and process supervision | Knave |
| Persistent settings and private desktop IPC | Knave |
| Wayland compositor, focus, input, layout, and rendering | Villain |
| Shell presentation and interaction | Knave Shell |

Every change to a shared ID, IPC message, configuration key, or lifecycle path
must inspect all consumers, update the coordinated packages, and include the
relevant direct/nested live-test coverage.

## Documentation

- [Architecture index](architecture/README.md)
- [Component boundaries](architecture/component-boundaries.md)
- [Performance policy](architecture/performance.md)
- [Change-impact checklist](architecture/change-impact.md)
- [Agent instructions](../../crates/villain/AGENTS.md)

## Window focus

Focusing a floating window raises its floating family, with dialogs above their
parents. This applies to clicks, keyboard/API focus and hover when
`focus_follows_mouse` is enabled. Stacking survives relayout and workspace
switches without changing tiling order or the MRU keyboard-cycle sequence.

Clicks on empty space or noninteractive panels preserve the focused visible
window. If focus is missing, the most recently focused visible window is
selected. Workspace switches, minimization, and closure also restore visible
window focus. Keyboard-interactive shell surfaces such as overview and launchers
can take focus; empty workspaces, fully minimized workspaces, host focus loss,
and suspended TTY sessions can have no focused window. Shortcut-driven focus
changes apply immediately, including each Tab press while MOD stays held.
Intercepted modifier releases update the focused client to prevent stuck modifiers.

`MOD+Tab` cycles focus across the workspace's windows, and `MOD+Shift+Tab`
walks the cycle backwards. Both wrap. The walk order comes from
`compositor.focus_cycle_order` in Knave's configuration: `layout` walks the
master, then the stack top to bottom, and `mru` walks windows from most
recently focused down. Cycle steps do not rewrite the recency order, so
repeated presses keep walking one order instead of bouncing between the two
most recent windows. Minimized windows and dialogs hidden behind a minimized
window are skipped. If the focused window is maximized or fullscreen, cycling
away leaves the overlay, un-maximizes it and focuses the target, so the
shortcut never selects a window that stays invisible behind the overlay.

`MOD+H/J/K/L` move focus to the nearest window in that direction across the
workspace layout; a missing neighbor keeps focus. Distance ties resolve by
layout order. Floating windows participate.

`MOD+SHIFT+H/J/K/L` move the focused window left/down/up/right. Tiled
windows swap with the nearest tile in that direction; floating windows move
32 logical pixels per press, constrained to the output. Restore maximized or
fullscreen windows before moving them.

```toml
[compositor]
focus_cycle_order = "layout" # or "mru"

[compositor.input]
focus_follows_mouse = true # false switches focus on click only
allow_virtual_keyboard = true # false denies virtual-keyboard protocol clients
```

## Keyboard shortcut inhibition

Clients can create the standard `zwp_keyboard_shortcuts_inhibit_manager_v1`
inhibitor for a surface. While that surface has keyboard focus, Villain
activates the inhibitor and forwards every key to the client instead of
matching compositor bindings, so recorders, terminal emulators and remote
desktop clients cannot lose chords. Losing focus or destroying the inhibitor
restores normal binding handling. On a direct TTY, Ctrl+Alt+F1..F12
still switch virtual terminals. Ctrl+Alt+Backspace has no default action.
An explicit `quit` binding ends the session and respects shortcut inhibition.

## Application global shortcuts

Applications use the XDG `org.freedesktop.portal.GlobalShortcuts` interface.
The Knave portal backend registers preferred triggers with Villain through the
private desktop API; Villain rejects triggers already claimed by compositor
bindings or another registered application. The portal sends `Activated` when
the key is pressed and `Deactivated` when it is released. Closing the portal
session removes its registrations. Configurable shortcut assignment is not yet
available, so apps should provide a preferred trigger and handle an empty bind
result when it conflicts.

## Move to workspace

`MOD+Shift+1` through `MOD+Shift+9` send the focused window to that
workspace; `MOD+Shift+0` sends it to workspace 10. Additional workspaces can
be selected with a custom `workspace` binding or by advancing from the dynamic
tail. You stay on the current workspace and focus returns to the most recently
focused visible window.
Selecting the current workspace does nothing. Parent windows and their dialogs
move together, retaining floating, minimized, maximized and fullscreen state.
Custom bindings use `dispatch = "move-to-workspace"` with `args = ["2"]`.
This is a Villain binding action.

## Last workspace

`MOD+grave` (the grave/tilde key, without Shift) returns to the last workspace
used. Repeated presses toggle between the two most recent workspaces, including
empty ones regardless of `compositor.workspace.skip_empty`. Selecting the active
workspace again preserves history; before the first switch this shortcut does
nothing. History lasts for the compositor session. `MOD+Left/Right` still navigate
in workspace order.

Override the shortcut in `~/.config/knave/config.toml`, then run `knave reload`:

```toml
[[compositor.bind]]
keys = "MOD+GRAVE" # TILDE and ~ are aliases for GRAVE
dispatch = "workspace"
args = ["1"]

[[compositor.bind]]
keys = "MOD+B"
dispatch = "last-workspace"
```

## Maximize and restore

Applications open unmaximized, even when they request a restored maximized state.
Startup requests are ignored until one second after their first content frame
callback. User maximize shortcuts and commands work immediately.

`MOD+F` toggles maximization in the default binding set. Maximized windows fill
usable workspace space, keeping layer-shell panels and application chrome.
Fullscreen is a separate state and takes precedence while active; top-layer
surfaces such as the status bar are hidden until fullscreen ends. Unmaximizing
restores tiled placement or saved floating geometry; minimize/restore retains
the maximized state. Explicitly focusing an unrelated hidden window restores
the normal layout. Child dialogs remain visible above their maximized parent.

    knave dispatch maximize
    knave dispatch unmaximize
    knave dispatch toggle-maximize

Custom bindings override the default with the same key combination; other
defaults stay active. Add this to the existing canonical Knave configuration
when overriding a binding:

```toml
[[compositor.bind]]
keys = "MOD+F"
dispatch = "toggle-maximize"
```

See [maximization policy](architecture/maximization.md).

## Master/stack resizing

Edit the existing
`[compositor]` table in `~/.config/knave/config.toml`:

```toml
[compositor]
master_percent = 60 # 60% master, 40% stack; default 50, valid range 10..90
```

Left-drag within five logical pixels of the main vertical divider. The cursor
changes to a horizontal resize cursor. Default shortcuts are `MOD+Ctrl+Left`
(shrink master by 5 percentage points), `MOD+Ctrl+Right` (grow by 5), and
`MOD+Ctrl+R` (reset to the configured default). Each key press makes one step.
`MOD` is the configured modkey, normally Super.

Custom bindings override the defaults with the same key combination. Append
these entries to your existing configuration to use them; change the keys or
signed step size as desired:

```toml
[[compositor.bind]]
keys = "MOD+CTRL+LEFT"
dispatch = "resize-master"
args = ["-5"]

[[compositor.bind]]
keys = "MOD+CTRL+RIGHT"
dispatch = "resize-master"
args = ["5"]

[[compositor.bind]]
keys = "MOD+CTRL+R"
dispatch = "reset-master"
```

Run `knave reload` after editing. Resizing is per workspace and lasts
until reset or restart; reload preserves manual overrides. The percentage is
clamped to 10–90%. Resize actions do nothing with fewer than two tiled windows
or while a maximized/fullscreen window covers the layout. These are Villain keybinding actions,
not new desktop IPC commands.

## Moving and resizing windows

- `MOD+left drag` moves floating windows or picks up live tiled windows. Drop a
  tile onto another tile to swap positions; Escape or an invalid drop returns it.
- `MOD+right drag` resizes a floating window from the nearest corner, or adjusts
  the tiled master/stack ratio. Floating borders/corners also resize with an
  unmodified left drag, including a five-pixel exterior hit margin.
- Drag a horizontal divider between stack windows to change only those two
  heights. Other stack windows retain their heights. Proportions survive workspace
  switches and expanded states and reset on restart.
- `MOD+V` toggles the focused window between tiled and floating, remembering its
  floating rectangle and position in the tiled order.

Custom `[[compositor.bind]]` entries accept `BUTTON_LEFT`, `BUTTON_RIGHT`, and
`BUTTON_MIDDLE` alongside keyboard keys, for example:

```toml
[[compositor.bind]]
keys = "MOD+BUTTON_LEFT"
dispatch = "move-window"
args = ["pointer"]
```

`move-window`, `resize-window` and `toggle-floating` are binding actions and
`knave dispatch` commands. Keyboard/CLI move and resize default to the focused
window and enter a modal interaction: move the pointer, left click or Enter to
commit, Escape to cancel. CLI selectors are `--target pointer` or `--window ID`;
`resize-window --edge top-left` selects a floating edge/corner explicitly. Resize
without an edge chooses the nearest corner. CLI acknowledgement means the
interaction started, not that it has finished. Restore maximized/fullscreen
windows before dragging. No operation changes workspaces in this feature.

## Screenshots

Screenshot shortcuts are unbound by default. The table shows optional bindings
from the example configuration. You can also run `knave dispatch screenshot
<region|output|window> <save|clipboard>`.

Screenshot bindings capture Villain's composed output directly. Region capture
freezes the visible outputs before selection starts. Drag with the left button
on one output or across several, and press `Escape` to cancel. Gaps between
outputs are transparent in the PNG. The compositor retains focus and intercepts
selection input, so the frozen images keep tooltips and other layer surfaces
visible.

| Shortcut | Action |
| --- | --- |
| `Print` | Drag a region and save it |
| `Shift+Print` | Save the output |
| `MOD+Print` | Save the focused window |
| `Ctrl+Print` | Drag a region and copy PNG |
| `Ctrl+Shift+Print` | Copy the output as PNG |
| `MOD+Shift+Print` | Copy the focused window as PNG |

Saved files go in `Screenshots` under the Pictures folder. An absolute
`XDG_PICTURES_DIR` environment override takes precedence over the Pictures
location in `$XDG_CONFIG_HOME/user-dirs.dirs` (normally `~/.config/user-dirs.dirs`).
If neither supplies a location, Villain uses `~/Pictures`.
Every capture also posts a notification with an image preview. Saved captures
show their path and open it with `xdg-open` when the notification is activated;
clipboard captures are preview-only. Custom bindings override matching defaults
and are additive otherwise; these actions use `dispatch = "screenshot"` with
arguments `region|output|window` and `save|clipboard`.

PNG encoding, preview generation and file writes run on a worker. Only one
capture can be processed at a time. A successful dispatch accepts the request.
The notification confirms completion, and later failures go to the compositor log.
A newer clipboard selection supersedes a pending screenshot copy.

## Window appearance

Configure independent window gap edges, border widths and colors, corner radii,
focus opacity, per-side shadows and background blur through Knave's
`[compositor.appearance]` settings. Maximized effects are individually opt-in;
fullscreen always bypasses effects. Validate with `knave config check` and reload
with `knave reload` after deploying the matching compositor. See
[window appearance](architecture/window-appearance.md) for implementation,
compatibility, rollout and resource behavior; the full TOML reference belongs to Knave.

## Selective screen sharing

Villain exposes standard foreign-toplevel enumeration and window image sources
for portal window sharing. A window source stays tied to its original window
across stacking, resizing and workspace switches; closing it stops the source.
Knave's private workspace capture protocol accepts immutable arbitrary workspace
sets. It freezes the last allowed frame on excluded workspaces without rendering
excluded content, and produces black until the first allowed frame. Sessions are
bounded to eight and canvases to eight million pixels. Shell layers and overview
panes are excluded from workspace capture. See Knave ADR 0007 for deployment and
compatibility; multiple-monitor selection remains out of scope.

## Workspace animations

Keyboard, bar and control-command workspace switches slide windows and wallpaper
for 160 ms; focus and workspace state change immediately. Next/previous keep their
direction through skipped empty slots and dynamic workspace creation. Repeated
switches retarget from current positions. Panels and the cursor remain stationary. Pointer clicks
and scrolling finish the transition before delivery. See the
[motion design](architecture/workspace-motion.md) for ownership and interruptions.

## Workspace swipes

Three-finger horizontal touchpad swipes move workspace scenes with your fingers.
Left advances and creates a workspace at the dynamic tail when needed; right
goes back and stops at the first workspace. Release beyond a quarter of the
output width commits; shorter or cancelled swipes settle back.
Panels and the cursor stay stationary. See the
[Knave gesture contract](../architecture/decisions/0010-workspace-swipes.md).
Override entries under `[[compositor.gesture.bind]]` by fingers and direction;
`action = "none"` disables the matching compositor gesture. These are Villain
actions, not knave commands. Reload applies validated changes atomically.

Other libinput pointer gestures pass through to the focused client: pinch
forwards scale, center movement and rotation, while hold forwards begin/end.

To skip empty slots when cycling with next/previous shortcuts or swipes, set
`skip_empty = true` under `[compositor.workspace]` and reload. It defaults to
false; number shortcuts and bar clicks reach predefined slots and the existing
dynamic tail, while next/previous navigation grows the tail. Minimized windows
count as occupied. The default keeps one predefined workspace and one dynamic
workspace. Set `predefined` to a larger positive number to keep a contiguous
prefix permanently; the compositor retains all workspaces through the highest
occupied slot and one empty workspace after it. Empty slots are removed only
from the end, never between retained workspaces. With `skip_empty = true`,
forward navigation uses the next blank slot if no occupied workspace lies ahead.

Night Light uses Knave Session's validated desktop command to apply a color
transform to the complete physical/nested output. It includes shell layers and
the cursor; capture source textures keep their original colors. This feature
requires matching Knave and Shell builds (Knave ADR 0013), with no external
hyprsunset/gamma-control dependency.
